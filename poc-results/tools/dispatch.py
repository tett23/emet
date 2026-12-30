import re,sys
root=sys.argv[1]
names={}
def const(lit):
    n=lit.replace("'","_prime").replace("::","_at_")
    n=re.sub(r"(?<=[a-z0-9])(?=[A-Z])","_",n); n=re.sub(r"[^A-Za-z0-9_]","_",n).upper()
    if n[0].isdigit(): n="N"+n
    while n in names and names[n]!=lit: n+="_"
    names[n]=lit; return n
def skip(s,i):
    """index after the token at i when it is a string, char, comment; else i"""
    if i>=len(s): return i
    if s.startswith("//",i): return s.index("\n",i)
    if s[i]=='"':
        j=i+1
        while s[j]!='"': j+=2 if s[j]=="\\" else 1
        return j+1
    if s[i]=="'":
        m=re.match(r"'(\\.[^']*|[^\\'])'",s[i:])
        if m: return i+m.end()
    return i
def matchblock(s,start):
    i=s.index("{",start); out=s[:i+1]; i+=1; count=0
    # arms
    while True:
        # pattern until => at depth 0, or closing }
        depth=0; j=i; pat_start=i; commas=[]; 
        while True:
            k=skip(s,j)
            if k!=j: j=k; continue
            c=s[j]
            if depth==0 and c=="}": return out+s[i:], count
            if depth==0 and s.startswith("=>",j): break
            if c in "([{": depth+=1
            if c in ")]}": depth-=1
            j+=1
        pat=s[i:j]
        # first element: from first "(" to first comma at depth 1
        a=0
        while True:
            k=skip(pat,a)
            if k!=a: a=k; continue
            if a>=len(pat) or pat[a]=="(": break
            a+=1
        if a<len(pat):
            d=0; b=a
            while b<len(pat):
                k=skip(pat,b)
                if k!=b: b=k; continue
                if pat[b] in "([{": d+=1
                if pat[b] in ")]}": d-=1
                if pat[b]=="," and d==1: break
                b+=1
            first=pat[a:b]
            new=re.sub(r'"([^"]+)"',lambda m:"names::"+const(m.group(1)),first)
            count+=new.count("names::")
            pat=pat[:a]+new+pat[b:]
        out+=pat; i=j
        # body: after =>, if starts with { then to matching }, else to comma depth 0
        j=i+2
        while s[j].isspace(): j+=1
        if s[j]=="{":
            d=0
            while True:
                k=skip(s,j)
                if k!=j: j=k; continue
                if s[j]=="{": d+=1
                if s[j]=="}":
                    d-=1
                    if d==0: break
                j+=1
            j+=1
            if s[j]==",": j+=1
        else:
            d=0
            while True:
                k=skip(s,j)
                if k!=j: j=k; continue
                if s[j] in "([{": d+=1
                if s[j] in ")]}":
                    if d==0: break
                    d-=1
                if s[j]=="," and d==0: j+=1; break
                j+=1
        out+=s[i:j]; i=j
for f,heads in ((root+"/src/eval.rs",["        match (name, args.as_slice()) {","        match (name, args) {"]),(root+"/src/eval/typeclassopedia.rs",["        let result = match (name, args) {"])):
    s=open(f).read()
    for h in heads:
        assert s.count(h)==1,(f,h,s.count(h))
        at=s.index(h); s,c=matchblock(s,at); s=s.replace(h,h.replace("(name,","(names::id(name),"),1); print(f,h.strip(),c)
    if f.endswith("eval.rs"): s=s.replace("mod name;\n","mod name;\nmod names;\n",1)
    open(f,"w").write(s)
with open(root+"/src/eval/names.rs","w") as o:
    o.write('''//! The builtins of the evaluator by number, so that a call finds its builtin with one search of
//! numbers instead of a comparison with the name of each one.

/// The number of the builtin `name`: the 64-bit FNV-1a hash of its name.
pub(super) const fn id(name: &str) -> u64 {
    let bytes = name.as_bytes();
    let mut hash = 0xcbf2_9ce4_8422_2325;
    let mut at = 0;
    while at < bytes.len() {
        hash = (hash ^ bytes[at] as u64).wrapping_mul(0x0100_0000_01b3);
        at += 1;
    }
    hash
}

''')
    for n in sorted(names): o.write(f'pub(super) const {n}: u64 = id("{names[n]}");\n')
print(len(names))
