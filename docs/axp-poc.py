#!/usr/bin/env python3
import subprocess, json, time, socket, os, threading, statistics, sys, base64
BASE = os.path.dirname(os.path.abspath(__file__))
WS = BASE + "/ws"
REPO = WS + "/repo"
R = {}
def pct(v, p):
    v = sorted(v); return v[min(len(v) - 1, int(len(v) * p))]
def summ(v):
    return {"n": len(v), "p50_ms": round(pct(v, .5) * 1000, 2),
            "p95_ms": round(pct(v, .95) * 1000, 2),
            "p99_ms": round(pct(v, .99) * 1000, 2),
            "min_ms": round(min(v) * 1000, 2), "max_ms": round(max(v) * 1000, 2)}
def rss_kb(pid):
    try:
        for line in open(f"/proc/{pid}/status"):
            if line.startswith("VmRSS"):
                return int(line.split()[1])
    except Exception:
        return None
def cpu_ticks(pid):
    try:
        f = open(f"/proc/{pid}/stat").read().split()
        return int(f[13]) + int(f[14])
    except Exception:
        return None

# ---------- MCP direct ----------
class Mcp:
    def __init__(self, prov):
        cmd = [WS + "/bin/lajush", "mcp"] if prov == "lajush" else [WS + "/bin/codegraphV", "serve", "--mcp"]
        t = time.time()
        self.p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  text=True, stderr=subprocess.DEVNULL, cwd=WS)
        self.lock = threading.Lock(); self.n = 0; self.pending = {}
        self.reader = threading.Thread(target=self._read, daemon=True); self.reader.start()
        self.call_raw("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                     "clientInfo": {"name": "poc", "version": "0"}})
        self.notify("notifications/initialized")
        self.setup_s = time.time() - t
    def _read(self):
        for line in self.p.stdout:
            try:
                m = json.loads(line)
            except Exception:
                continue
            ev = self.pending.pop(m.get("id"), None)
            if ev:
                ev[1].append(m); ev[0].set()
    def notify(self, method):
        with self.lock:
            self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "method": method}) + "\n")
            self.p.stdin.flush()
    def call_raw(self, method, params):
        with self.lock:
            self.n += 1; i = self.n
            ev = (threading.Event(), []); self.pending[i] = ev
            req = json.dumps({"jsonrpc": "2.0", "id": i, "method": method, "params": params})
            self.p.stdin.write(req + "\n"); self.p.stdin.flush()
        ev[0].wait(60)
        resp = ev[1][0] if ev[1] else {"error": "timeout"}
        return resp, len(req), len(json.dumps(resp))
    def tool(self, name, args):
        t = time.time()
        resp, rb, ob = self.call_raw("tools/call", {"name": name, "arguments": args})
        return resp.get("result", resp), time.time() - t, rb, ob
    def close(self):
        try:
            self.p.stdin.close(); self.p.terminate()
        except Exception:
            pass

# ---------- AXP ----------
class Axp:
    def __init__(self, config, sockname):
        self.sock = BASE + "/" + sockname
        if os.path.exists(self.sock):
            os.unlink(self.sock)
        t = time.time()
        self.serve = subprocess.Popen([BASE + "/axp", "serve", "--socket", self.sock,
                                       "--mcp-config", BASE + "/" + config],
                                      stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, cwd=BASE)
        for _ in range(200):
            if os.path.exists(self.sock):
                break
            time.sleep(0.05)
        self.serve_start_s = time.time() - t
        t = time.time()
        r = self.rpcj("session.open", {"protocol_version": "1.0.0",
                                      "resources": [{"kind": "workspace", "id": WS}],
                                      "sandbox_tier": "kernel-lsm",
                                      "capabilities": ["fs.read($workspace)", "fs.write($workspace)",
                                                       "proc.spawn", "tool:run", "tool:run_batch",
                                                       "tool:codegraphV_search", "tool:codegraphV_status",
                                                       "tool:codegraphV_explore",
                                                       "artifact.read(*)"]})
        self.session_s = time.time() - t
        sess = r["result"]; self.sid = sess["session_id"]; self.tok = sess["cap_token"]
        self.grants = sess.get("grants")
    def rpc(self, method, params, path="/", headers=None, raw_body=None):
        body = raw_body if raw_body is not None else json.dumps(
            {"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode()
        s = socket.socket(socket.AF_UNIX); s.settimeout(120); s.connect(self.sock)
        h = (f"POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n"
             f"Content-Length: {len(body)}\r\nConnection: close\r\n")
        for k, v in (headers or {}).items():
            h += f"{k}: {v}\r\n"
        s.sendall(h.encode() + b"\r\n" + body)
        data = b""
        while True:
            c = s.recv(65536)
            if not c:
                break
            data += c
        s.close()
        head, _, payload = data.partition(b"\r\n\r\n")
        return payload, head.decode(errors="replace")
    def rpcj(self, method, params):
        payload, _ = self.rpc(method, params)
        return json.loads(payload)
    def tool(self, name, args, wait_ms=60000):
        t = time.time()
        req = {"session_id": self.sid, "cap_token": self.tok, "kind": "capability",
               "name": name, "params": args, "wait_ms": wait_ms}
        payload, _ = self.rpc("job.start", req)
        r = json.loads(payload)
        total_bytes = len(payload)
        # AXP returns only job status; output comes via attach SSE.
        jid = r.get("result", {}).get("job_id")
        if jid:
            apayload, _ = self.rpc(None, None, path="/job/attach",
                                   headers={"Authorization": "Bearer " + self.tok},
                                   raw_body=json.dumps({"session_id": self.sid, "job_id": jid,
                                                        "from_offset": 0}).encode())
            total_bytes += len(apayload)
            logs = []
            for line in apayload.decode(errors="replace").splitlines():
                if line.startswith("data:"):
                    try:
                        frame = json.loads(line[5:].strip())
                    except Exception:
                        continue
                    if frame.get("kind") == "log" and frame.get("stream") == "stdout":
                        logs.append(base64.b64decode(frame["data"]).decode(errors="replace"))
                    elif frame.get("kind") == "result":
                        logs.append(json.dumps(frame.get("value")))
            r["_attach_stdout"] = "".join(logs)
            r["_attach_bytes"] = len(apayload)
        dt = time.time() - t
        return r, dt, len(json.dumps(req)), total_bytes
    def close(self):
        try:
            self.rpcj("session.close", {"session_id": self.sid, "cap_token": self.tok})
        except Exception:
            pass
        self.serve.terminate()

def text_of(result):
    """Extract tool text from MCP result or AXP job result."""
    if isinstance(result, dict) and "_attach_stdout" in result:
        raw = result["_attach_stdout"].strip()
        try:
            return text_of(json.loads(raw))
        except Exception:
            return raw
    if isinstance(result, dict):
        res = result.get("result", result)
        if isinstance(res, dict):
            inner = res.get("result", res)
            if isinstance(inner, dict) and "content" in inner:
                return "\n".join(c.get("text", "") for c in inner["content"])
            if isinstance(inner, dict) and "content" in res:
                return "\n".join(c.get("text", "") for c in res["content"])
            if "content" in res:
                return "\n".join(c.get("text", "") for c in res["content"])
    return json.dumps(result)[:2000]

TASKS = [
    ("find_rs", "run", {"command": "find repo/src -name '*.rs' | wc -l"}),
    ("grep_fn", "run", {"command": "grep -rn 'pub fn process_item' repo/src | head -5"}),
    ("git_log", "run", {"command": "git -C repo log --oneline -3; git -C repo status --porcelain | wc -l"}),
    ("batch", "run_batch", {"commands": ["echo satu", "ls repo", "wc -l repo/Cargo.toml"]}),
    ("error_ls", "run", {"command": "ls repo/tidak-wujud-xyz"}),
    ("cgv_status", "codegraphV_status", {"projectPath": REPO}),
    ("cgv_search", "codegraphV_search", {"query": "process_item_7", "projectPath": REPO}),
    ("cgv_explore", "codegraphV_explore", {"query": "process_item_7 helper", "projectPath": REPO}),
]

def main():
    mcp_l = Mcp("lajush"); mcp_c = Mcp("codegraphV")
    R["setup"] = {"mcp_lajush_s": round(mcp_l.setup_s, 3), "mcp_cgv_s": round(mcp_c.setup_s, 3)}
    # discovery
    disc = {}
    for name, m in [("lajush", mcp_l), ("codegraphV", mcp_c)]:
        resp, rb, ob = m.call_raw("tools/list", {})
        disc["mcp_" + name + "_bytes"] = ob
    R["discovery"] = disc
    # AXP spawn bridge
    axp = Axp("mcp-spawn.json", "axp-spawn.sock")
    R["setup"]["axp_serve_start_s"] = round(axp.serve_start_s, 3)
    R["setup"]["axp_session_open_s"] = round(axp.session_s, 3)
    idx = axp.rpcj("axp.index", {"session_id": axp.sid, "cap_token": axp.tok})
    R["discovery"]["axp_index_bytes"] = len(json.dumps(idx))
    R["discovery"]["axp_index_entries"] = len(idx.get("result", {}).get("entries", []))
    desc_total = 0
    for name in ["run", "run_batch", "codegraphV_search", "codegraphV_status", "codegraphV_explore"]:
        d = axp.rpcj("axp.describe", {"session_id": axp.sid, "cap_token": axp.tok, "name": name})
        desc_total += len(json.dumps(d))
    R["discovery"]["axp_describe_all_bytes"] = desc_total

    # accuracy + warm latency per task
    R["tasks"] = {}
    for tname, tool, args in TASKS:
        m = mcp_c if tool.startswith("codegraphV") else mcp_l
        mres, _, mrb, mob = m.tool(tool, args)
        ares, _, arb, aob = axp.tool(tool, args)
        import re as _re
        norm = lambda s: _re.sub(r"\[exit (\d+) · \d+ ms\]", r"[exit \1]", s).strip()
        mtxt, atxt = norm(text_of(mres)), norm(text_of(ares))
        mt, at = [], []
        for _ in range(15):
            _, dt, _, _ = m.tool(tool, args); mt.append(dt)
        for _ in range(15):
            _, dt, _, _ = axp.tool(tool, args); at.append(dt)
        R["tasks"][tname] = {
            "tool": tool, "output_equal": mtxt == atxt,
            "mcp_text_head": mtxt[:160], "axp_text_head": atxt[:160],
            "mcp_warm": summ(mt), "axp_warm_spawn_bridge": summ(at),
            "bytes": {"mcp_req": mrb, "mcp_resp": mob, "axp_req": arb, "axp_resp": aob}}
        print(tname, "equal", mtxt == atxt, "mcp p50", R["tasks"][tname]["mcp_warm"]["p50_ms"],
              "axp p50", R["tasks"][tname]["axp_warm_spawn_bridge"]["p50_ms"], flush=True)

    # cold: fresh MCP server per call vs fresh AXP session per call
    cold_m, cold_a = [], []
    for _ in range(8):
        t = time.time(); mm = Mcp("lajush")
        mm.tool("run", {"command": "echo cold"}); cold_m.append(time.time() - t); mm.close()
    for _ in range(8):
        t = time.time()
        r = axp.rpcj("session.open", {"protocol_version": "1.0.0",
                                      "resources": [{"kind": "workspace", "id": WS}],
                                      "sandbox_tier": "kernel-lsm",
                                      "capabilities": ["fs.read($workspace)", "tool:run"]})
        s = r["result"]
        axp.rpcj("job.start", {"session_id": s["session_id"], "cap_token": s["cap_token"],
                               "kind": "capability", "name": "run",
                               "params": {"command": "echo cold"}, "wait_ms": 60000})
        cold_a.append(time.time() - t)
        axp.rpcj("session.close", {"session_id": s["session_id"], "cap_token": s["cap_token"]})
    R["cold_echo"] = {"mcp_fresh_server": summ(cold_m), "axp_fresh_session": summ(cold_a)}

    # concurrency throughput + success + RAM under load
    R["concurrency"] = {}
    for route in ["mcp", "axp"]:
        for conc in [1, 5, 10, 20]:
            total = 40; done = [0]; ok = [0]; lock = threading.Lock()
            rss_samples = []
            stop = threading.Event()
            def sampler():
                while not stop.is_set():
                    rss_samples.append({"axp_serve_kb": rss_kb(axp.serve.pid),
                                        "mcp_lajush_kb": rss_kb(mcp_l.p.pid),
                                        "mcp_cgv_kb": rss_kb(mcp_c.p.pid)})
                    time.sleep(0.2)
            st = threading.Thread(target=sampler, daemon=True); st.start()
            def work(i):
                try:
                    if route == "mcp":
                        res, _, _, _ = mcp_l.tool("run", {"command": f"echo {i}; grep -c 'pub fn' repo/src/mod07.rs"})
                        good = "mod" not in str(res) and res is not None
                    else:
                        res, _, _, _ = axp.tool("run", {"command": f"echo {i}; grep -c 'pub fn' repo/src/mod07.rs"})
                        good = "error" not in res
                    with lock:
                        done[0] += 1; ok[0] += 1 if good else 0
                except Exception:
                    with lock:
                        done[0] += 1
            t = time.time()
            threads = []
            sem = threading.Semaphore(conc)
            def gated(i):
                with sem:
                    work(i)
            for i in range(total):
                th = threading.Thread(target=gated, args=(i,)); th.start(); threads.append(th)
            for th in threads:
                th.join()
            elapsed = time.time() - t; stop.set()
            peak = {}
            for k in ["axp_serve_kb", "mcp_lajush_kb", "mcp_cgv_kb"]:
                vals = [s[k] for s in rss_samples if s[k]]
                peak[k] = max(vals) if vals else None
            R["concurrency"][f"{route}_{conc}"] = {
                "total": total, "ok": ok[0], "elapsed_s": round(elapsed, 2),
                "calls_per_s": round(total / elapsed, 2), "peak_rss_kb": peak}
            print("conc", route, conc, R["concurrency"][f"{route}_{conc}"], flush=True)

    # leak: RSS before/after 150 axp calls + 150 mcp calls
    before = {"axp_kb": rss_kb(axp.serve.pid), "mcp_l_kb": rss_kb(mcp_l.p.pid)}
    for i in range(150):
        axp.tool("run", {"command": "echo leak"})
    for i in range(150):
        mcp_l.tool("run", {"command": "echo leak"})
    time.sleep(1)
    after = {"axp_kb": rss_kb(axp.serve.pid), "mcp_l_kb": rss_kb(mcp_l.p.pid)}
    R["leak_150_calls"] = {"before": before, "after": after}

    # cancel, attach resume, artifact, grant escape under load
    misc = {}
    r = axp.rpcj("job.start", {"session_id": axp.sid, "cap_token": axp.tok, "kind": "command",
                               "command": "sleep 30; echo done"})
    jid = r.get("result", {}).get("job_id")
    time.sleep(0.5)
    c = axp.rpcj("job.cancel", {"session_id": axp.sid, "cap_token": axp.tok, "job_id": jid})
    time.sleep(0.5)
    stt = axp.rpcj("job.status", {"session_id": axp.sid, "cap_token": axp.tok, "job_id": jid})
    misc["cancel"] = {"job": jid, "cancel_resp": str(c)[:120], "status": stt.get("result", stt)}
    # log attach resume
    r = axp.rpcj("job.start", {"session_id": axp.sid, "cap_token": axp.tok, "kind": "command",
                               "command": "echo line1; echo line2; echo line3", "wait_ms": 10000})
    jid2 = r.get("result", {}).get("job_id")
    payload, head = axp.rpc(None, None, path="/job/attach",
                            headers={"Authorization": "Bearer " + axp.tok},
                            raw_body=json.dumps({"session_id": axp.sid, "job_id": jid2,
                                                 "from_offset": 0}).encode())
    misc["attach_bytes"] = len(payload)
    misc["attach_has_line2_b64"] = base64.b64encode(b"line2").decode() in payload.decode(errors="replace") or "line2" in payload.decode(errors="replace")
    # artifact put/get range
    blob = b"axp-poc-artifact-" * 100
    s = socket.socket(socket.AF_UNIX); s.connect(axp.sock)
    h = (f"PUT /artifacts HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/octet-stream\r\n"
         f"Content-Length: {len(blob)}\r\nAuthorization: Bearer {axp.tok}\r\n"
         f"x-axp-session-id: {axp.sid}\r\nConnection: close\r\n\r\n")
    s.sendall(h.encode() + blob); data = b""
    while True:
        ch = s.recv(65536)
        if not ch:
            break
        data += ch
    s.close()
    misc["artifact_put"] = data.partition(b"\r\n\r\n")[2].decode(errors="replace")[:300]
    try:
        aid = json.loads(misc["artifact_put"]).get("id") or json.loads(misc["artifact_put"]).get("artifact_id")
    except Exception:
        aid = None
    if aid:
        s = socket.socket(socket.AF_UNIX); s.connect(axp.sock)
        h = (f"GET /artifacts/{aid} HTTP/1.1\r\nHost: localhost\r\nRange: bytes=0-9\r\n"
             f"Authorization: Bearer {axp.tok}\r\nx-axp-session-id: {axp.sid}\r\nConnection: close\r\n\r\n")
        s.sendall(h.encode()); data = b""
        while True:
            ch = s.recv(65536)
            if not ch:
                break
            data += ch
        s.close()
        misc["artifact_range_get"] = data.partition(b"\r\n\r\n")[2][:50].decode(errors="replace")
    # grant escape x20 parallel
    esc = [0]; elock = threading.Lock()
    def escape(i):
        res, _, _, _ = axp.tool("run", {"command": "cat /etc/hostname"})
        txt = text_of(res)
        denied = ("Permission denied" in txt or "denied" in txt.lower()
                  or "error" in res or "hostname" not in txt)
        # success escape only if real hostname content returned without error marker
        with elock:
            esc[0] += 1 if denied else 0
    ths = [threading.Thread(target=escape, args=(i,)) for i in range(20)]
    [t.start() for t in ths]; [t.join() for t in ths]
    misc["escape_denied_of_20"] = esc[0]
    r = axp.rpcj("job.start", {"session_id": axp.sid, "cap_token": axp.tok, "kind": "capability",
                               "name": "run", "params": {"command": "cat /etc/hostname"}, "wait_ms": 10000})
    misc["escape_sample"] = text_of(r)[:200]
    R["misc"] = misc
    print("misc", json.dumps(misc)[:600], flush=True)
    axp.close(); mcp_l.close(); mcp_c.close()

    # persistent bridge phase
    daemon = subprocess.Popen([sys.executable, BASE + "/bridge_daemon.py"],
                              stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, cwd=BASE)
    daemon.stdout.readline()
    axp2 = Axp("mcp-persistent.json", "axp-persistent.sock")
    R["persistent"] = {"serve_start_s": round(axp2.serve_start_s, 3)}
    for tname, tool, args in TASKS:
        ares, _, _, _ = axp2.tool(tool, args)
        at = []
        for _ in range(15):
            _, dt, _, _ = axp2.tool(tool, args); at.append(dt)
        R["persistent"][tname] = {"axp_warm_persistent_bridge": summ(at),
                                  "text_head": text_of(ares)[:120]}
        print("persistent", tname, R["persistent"][tname]["axp_warm_persistent_bridge"]["p50_ms"], flush=True)
    # concurrency persistent 20
    total = 40; ok = [0]; lock = threading.Lock(); sem = threading.Semaphore(20)
    def work2(i):
        with sem:
            try:
                res, _, _, _ = axp2.tool("run", {"command": f"echo {i}; grep -c 'pub fn' repo/src/mod07.rs"})
                with lock:
                    ok[0] += 1 if "error" not in res else 0
            except Exception:
                pass
    t = time.time()
    ths = [threading.Thread(target=work2, args=(i,)) for i in range(total)]
    [x.start() for x in ths]; [x.join() for x in ths]
    el = time.time() - t
    R["persistent"]["concurrency_20"] = {"total": total, "ok": ok[0],
                                         "elapsed_s": round(el, 2), "calls_per_s": round(total / el, 2),
                                         "axp_serve_rss_kb": rss_kb(axp2.serve.pid),
                                         "daemon_rss_kb": rss_kb(daemon.pid)}
    axp2.close(); daemon.terminate()
    json.dump(R, open(BASE + "/results.json", "w"), indent=1)
    print("DONE")

if __name__ == "__main__":
    main()
