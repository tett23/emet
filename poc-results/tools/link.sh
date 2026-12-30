#!/bin/bash
# link.sh NAME ARCHIVE : links the golem objects of golem-emet-ir with ARCHIVE as bin20/golem-NAME, without cabal
set -eu
P=/private/tmp/claude-clones; G=$P/golem-emet-ir; O=$P/ps-logs/emet-ir; export PATH=$HOME/.ghcup/bin:$PATH
T=/nix/store/mxzykyjd429llpnnvy1dvmvrv4sjb42f-llvm-21.1.8/bin/llvm-objcopy
$T --redefine-sym _rust_eh_personality=_golem_emet_rust_eh_personality $2 $G/emetlib/t.a && mv $G/emetlib/t.a $G/emetlib/libemet.a
if [ ! -d $O/pkgdb ]; then cp -R $G/dist-newstyle/packagedb/ghc-9.10.3 $O/pkgdb
 for f in $O/pkgdb/*.conf; do sed -i -e "s#$P/golem-map-poc/dist-newstyle#$G/dist-newstyle#g" -e "s#$P/golem-map-poc/third_party/emet/aarch64-apple-darwin/lib#$G/emetlib#g" $f; done
 ghc-pkg-9.10.3 --package-db=$O/pkgdb recache; fi
cd $G; B=dist-newstyle/build/aarch64-osx/ghc-9.10.3/golem-cli-0.1.0/x/golem/build/golem/golem-tmp
ids=$(python3 -c "
import json
for u in json.load(open('dist-newstyle/cache/plan.json'))['install-plan']:
    if u.get('component-name')=='exe:golem': print(' '.join('-package-id '+d for d in u['depends']))")
objs=$(find $B -name '*.o' ! -name '*.dyn_o')
ghc-9.10.3 -v1 -threaded -no-hs-main "-with-rtsopts=-N -A64m" -hide-all-packages -no-user-package-db -package-db $HOME/.cabal/store/ghc-9.10.3-fe9c/package.db -package-db $O/pkgdb $ids $objs -o $P/ps-logs/bin20/golem-$1
ls -l $P/ps-logs/bin20/golem-$1
