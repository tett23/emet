# ab.sh N BOOK... : interleaved golem builds with the trials off (golem-emt1, EMET_TRIALS="") and on (golem-emt8)
O=/private/tmp/claude-clones/ps-logs/emet-ir; n=$1; shift
for k in "$@"; do for i in $(seq $n); do
 EMET_TRIALS= $O/run.sh emt1 $k --timings=$O/out/ab-off-$(echo $k|tr / _)-$i.json --timings-detail
 $O/run.sh emt8 $k --timings=$O/out/ab-on-$(echo $k|tr / _)-$i.json --timings-detail
done; done
