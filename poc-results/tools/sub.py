import re,sys
f,root=sys.argv[1:3]
rows=[]
for l in open(f):
    if 'Sort by top' in l: break
    m=re.match(r'^([\s+!|:]*)(\d+) (\S+)',l)
    if m: rows.append((len(m.group(1)),int(m.group(2)),m.group(3)))
tot=0; self_={}; incl={}; i=0
while i<len(rows):
    d,n,s=rows[i]
    if root in s:
        tot+=n; j=i+1; st=[(d,n,s)]; block=[(d,n,s)]
        while j<len(rows) and rows[j][0]>d: block.append(rows[j]); j+=1
        for k,(dd,nn,ss) in enumerate(block):
            c=0; m=k+1; cd=None
            while m<len(block) and block[m][0]>dd:
                if cd is None: cd=block[m][0]
                if block[m][0]==cd: c+=block[m][1]
                m+=1
            self_[ss]=self_.get(ss,0)+nn-c
            # parent of malloc/free: attribute
            if ('malloc' in ss or 'free' in ss) and k:
                p=k-1
                while p>=0 and (block[p][0]>=dd ): p-=1
                if p>=0 and not('malloc' in block[p][2] or 'free' in block[p][2]): incl[(block[p][2])]=incl.get(block[p][2],0)+nn
        i=j
    else: i+=1
print('total',tot)
short=lambda s: re.sub(r'\d+','.',s)[-90:]
for s,n in sorted(self_.items(),key=lambda x:-x[1])[:18]: print('self',n,f'{n/tot*100:.1f}%',short(s))
for s,n in sorted(incl.items(),key=lambda x:-x[1])[:14]: print('alloc by',n,f'{n/tot*100:.1f}%',short(s))
