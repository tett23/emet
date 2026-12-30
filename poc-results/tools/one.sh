cd /private/tmp/claude-clones/emet-ir-poc; O=../ps-logs/emet-ir/it; n=$(basename $1); n=${n%-*}
CARGO_MANIFEST_DIR=$PWD EMET_TRIALS=1,2,3,4,5 $1 > $O/on-$n.txt 2>&1; echo "on $n rc=$? $(grep '^test result' $O/on-$n.txt)" >> ../ps-logs/emet-ir/it-on2.txt
