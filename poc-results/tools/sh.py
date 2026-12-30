import json,sys
for f in sys.argv[1:]:
    r=json.load(open(f))["root"]; t=r["cpuNs"]; o={}
    def w(n):
        o[n["phase"]]=o.get(n["phase"],0)+n["selfCpuNs"]
        for c in n["children"]: w(c)
    w(r); print(f, f"cpu={t/1e9:.1f}s", " ".join(f"{k}={v/t*100:.1f}%" for k,v in sorted(o.items(),key=lambda x:-x[1])[:9]))
