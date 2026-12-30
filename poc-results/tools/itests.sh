# itests.sh LOG NAME : runs the integration tests and the library tests that LOG built; NAME labels the results
cd /private/tmp/claude-clones/emet-ir-poc; O=../ps-logs/emet-ir/it
for x in $(grep -o 'target/debug[^)]*' $1); do n=$(basename $x); n=${n%-*}
 CARGO_MANIFEST_DIR=$PWD $x --skip cst:: > $O/$2-$n.txt 2>&1; echo "$2 $n rc=$? $(grep '^test result' $O/$2-$n.txt)"; done
