import re,sys
f,root=sys.argv[1:3]; st=[]; inc={}; tot=0
for l in open(f):
    if 'Sort by top' in l: break
    m=re.match(r'^([\s+!|:]*)(\d+) (\S+)',l)
    if not m: continue
    d,n,s=len(m.group(1)),int(m.group(2)),m.group(3)
    while st and st[-1][0]>=d: st.pop()
    ins=any(root in x for _,x in st)
    if root in s and not ins: tot+=n
    if ins and not any(x==s for _,x in st): inc[s]=inc.get(s,0)+n
    st.append((d,s))
print(tot)
for s,n in sorted(inc.items(),key=lambda x:-x[1])[:int(sys.argv[3])]: print(f'{n/tot*100:5.1f}%',re.sub(r'(Nt|C)s?[A-Za-z0-9]{10,}_(\d+)',r'\2',s)[:130])
