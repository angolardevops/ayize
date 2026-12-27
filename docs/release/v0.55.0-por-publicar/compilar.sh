#!/bin/bash
S=${S:?pasta de trabalho}
export LIBRARY_PATH=/opt/homebrew/lib LLVM_SYS_180_PREFIX=/opt/homebrew/opt/llvm@18 CARGO_BUILD_JOBS=4
unset CARGO_PROFILE_RELEASE_LTO AYIZE_GPU_THRESHOLD AYIZE_SCHED AYIZE_PROCS AYIZE_LANG AYIZE_GC CARGO_TARGET_DIR
b(){ local d=$1; shift; (cd $W/ayize-lang && CARGO_TARGET_DIR=$S/$d cargo build -q --release --locked "$@" > $S/$d.log 2>&1; echo "$d=$? $(date +%T)"); }
b r-nogpu -p ayize-cli & b r-gpu -p ayize-cli -p ayize-lsp --features ayize-cli/gpu & b r-jit -p ayize-cli -p ayize-lsp -p ayize-rt --features ayize-cli/jit &
( for k in 1 2 3; do docker run --rm --cpus 5 --platform linux/arm64 -v $W:/src:ro -v ayize-xbuild-tgt:/out -v ayize-xbuild-cargo:/usr/local/cargo/registry -v $S/linux-out:/bin-out -v $S/xbuild.sh:/xbuild.sh:ro rust:1.96-bookworm bash /xbuild.sh > $S/linux-build.log 2>&1; rc=$?; echo "linux=$rc $(date +%T)"; [ $rc = 0 ] && break; tail -2 $S/linux-build.log; sleep 15; done ) &
( cd $W/ayize-lang; export CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_TARGET_DIR=$S/r-dev; cargo test --locked --workspace --no-fail-fast > $S/t055.log 2>&1; echo "testes=$? $(date +%T)"; grep -E '^test result' $S/t055.log | awk '{p+=$4;f+=$6;i+=$8}END{print "passed",p,"failed",f,"ignored",i}'; cargo test --locked -p ayize-stdlib -- gradcheck 2>&1 | grep 'test result' | head -1; cargo clippy --locked --workspace --all-targets -- -D warnings > $S/clippy055.log 2>&1; echo "clippy=$?" ) &
wait
/bin/ls -la $S/r-*/release/ayize $S/linux-out; tail -1 $S/linux-build.log
echo "sujo=$(git -C $W status --porcelain | wc -l) $(git -C $W rev-parse --short HEAD)"; df -h /private/tmp | tail -1; echo FIM
