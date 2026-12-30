O=/private/tmp/claude-clones/ps-logs/emet-ir; mkdir -p $O/rec
for k in emet-generative-art manual chemistry regex-engine green-inks emet-book golem-suite-slides; do
 mkdir -p $O/rec/$k; rm -f $O/rec/$k/*
 EMET_TRIALS= EMET_IR_PHASES=1 EMET_RECORD=$O/rec/$k $O/run.sh emt1 $k --timings=$O/out/r-$k.json --timings-detail
 ls -la $O/rec/$k | tail -n +2 | awk '{print $5,$9}' | tail -2
done
