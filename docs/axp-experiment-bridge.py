#!/usr/bin/env python3
import subprocess,json,sys
# argv: call --provider X --tool Y --params {...}
a=sys.argv[1:]
prov=a[a.index("--provider")+1];tool=a[a.index("--tool")+1];params=json.loads(a[a.index("--params")+1])
cmds={"lajush":["/home/hatch/workspace/company/scratch/axp-exp/ws/bin/lajush","mcp"],"codegraphV":["/home/hatch/workspace/company/scratch/axp-exp/ws/bin/codegraphV","serve","--mcp"]}
prov="codegraphV" if tool.startswith("codegraphV") else "lajush"
p=subprocess.Popen(cmds[prov],stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True,stderr=subprocess.DEVNULL)
def send(m):
 p.stdin.write(json.dumps(m)+"\n");p.stdin.flush()
 if "id" in m: return json.loads(p.stdout.readline())
send({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"axp-bridge","version":"0"}}})
send({"jsonrpc":"2.0","method":"notifications/initialized"})
r=send({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":tool,"arguments":params}})
p.stdin.close();p.terminate()
print(json.dumps(r.get("result",r)))
