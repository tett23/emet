"""cmp.py BIN BOOK,... TRIALS...  interleaved replays: instructions (G) of load, calls, phases; RSS; differing responses"""
import glob,os,re,subprocess,sys
O='/private/tmp/claude-clones/ps-logs/emet-ir/'
bins,books,trials=sys.argv[1].split(','),sys.argv[2].split(','),sys.argv[3:]
for k in books:
    recs=[r for r in sorted(glob.glob(O+f'rec/{k}/*.rec')) if os.path.getsize(r)>0]
    for n in range(int(os.environ.get('N','2'))):
        for b in bins:
            for t in trials:
                e={**os.environ,'EMET_IR_PHASES':'1'}; e.pop('EMET_TRIALS',None)
                if t!='all': e['EMET_TRIALS']='' if t=='none' else t
                r=subprocess.run(['/usr/bin/time','-l',O+'replay-'+b,*recs],env=e,capture_output=True,text=True)
                o=r.stdout+r.stderr
                s=lambda p:sum(float(x) for x in re.findall(p,o))/1e9
                diff=sum(int(x) for x in re.findall(r'different=(\d+)',o))
                print(f"{k:20} {b} [{t}] load={s(r'loads=[0-9]+ ([0-9]+)'):.3f} calls={s(r'calls=[0-9]+ ([0-9]+) diff'):.3f} lower={s(r'eval: lower +runs= *[0-9]+ instructions= *([0-9]+)'):.3f} run={s(r'eval: run +runs= *[0-9]+ instructions= *([0-9]+)'):.3f} resp={s(r'call: (?:value|json)[^=]*= *[0-9]+ instructions= *([0-9]+)'):.3f} total={s(r'([0-9]+)  instructions'):.3f} RSS={s(r'([0-9]+)  maximum')*1e3:.0f}M diff={diff} rc={r.returncode}",flush=True)
