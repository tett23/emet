#!/bin/sh
# run.sh BIN BOOK [golem args] : one warm-cache build in my own copies, with time -l; logs to out/BIN-BOOK.log
O=/private/tmp/claude-clones/ps-logs/emet-ir; b=$1; k=$2; shift 2; mkdir -p $O/out $O/xdg
cd $O/books/$k; L=$O/out/$b-$(echo $k|tr / _).log
XDG_CACHE_HOME=$O/xdg /usr/bin/time -l $O/../bin20/golem-$b build --target pdf --format json --no-notices "$@" >$L.json 2>$L; echo "$b $k exit=$? $(grep -E 'instructions|maximum|real' $L | tr -s ' ' | tr '\n' ' ')"
(cd build/pdf && cat $(find . -name '*.pdf' -o -name layout-map.json -o -name pages.json | sort) | shasum -a 256 | cut -c1-12)
