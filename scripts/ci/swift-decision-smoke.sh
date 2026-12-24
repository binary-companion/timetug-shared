#!/usr/bin/env bash
# Release-only smoke run of the Swift decision bridge ("kit bridge") against the XCFramework that was just built.
# It archives the tracked TimeTugKit package plus ONLY the three fixture test files into a clean temporary package, so the
# production API is exercised without the test-clock glue (`Engine.newForTesting`, `advanceClock`) that
# scripts/dev/swift-test.sh adds, and runs them release-mode with `--no-parallel` in a process of their own. That is also
# where the process-global foreign-future handle count is asserted (`HandleDrain`, enabled by
# TT_SERIAL_GLOBAL_ASSERTIONS=1): it is meaningless while other tests run, so the parallel suite leaves it disabled.
# A negative control first removes the new constructor from a copy and requires the build to fail; then the intact copy
# must build and every expected test must have run.
# Usage: scripts/ci/swift-decision-smoke.sh [path/to/TimeTugEngineFFI.xcframework]   (default build/TimeTugEngineFFI.xcframework,
# from `scripts/dev/build-xcframework.sh --release`)
set -euo pipefail
cd "$(dirname "$0")/../.."
root="$PWD"
xcf="${1:-$root/build/TimeTugEngineFFI.xcframework}"
fixtures=(Fakes.swift ConstructionProbeTests.swift SwiftDecisionBridgeTests.swift)
fail() { echo "swift-decision-smoke: FAIL: $*" >&2; exit 1; }

[ -d "$xcf" ] || fail "no XCFramework at $xcf (run scripts/dev/build-xcframework.sh --release first)"
[ -f "$xcf/Info.plist" ] || fail "$xcf has no Info.plist"
lib=$(find "$xcf" -path '*macos*' -name 'libtimetug_engine_ffi.a' | head -1)
[ -n "$lib" ] || fail "$xcf has no macOS slice"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# The test-clock feature exports these; a library that has them is not the production build.
# `nm` without --no-llvm-bc fails on these Rust archives (LLVM version mismatch), and under `set -o pipefail` that
# failure used to read as a clean result. Symbols are read with --no-llvm-bc and the read itself must succeed, so a
# broken tool or wrong archive fails closed instead of silently passing.
syms="$work/symbols.txt"
if ! nm --no-llvm-bc -g "$lib" > "$syms" 2>"$work/nm.err"; then
  fail "could not read symbols from $lib: $(head -1 "$work/nm.err")"
fi
if grep -qiE 'advance_clock|new_for_testing' "$syms"; then
  fail "the XCFramework was built with the test-clock feature"
fi
# A production archive must actually export the new local-decision constructor this script is here to exercise.
grep -q 'new_with_local_decision_provider' "$syms" \
  || fail "the XCFramework does not export the local decision constructor"
grep -q 'new_with_runtime_providers' "$syms" \
  || fail "the XCFramework does not export the runtime providers constructor"

# Archive: tracked files only (a stray untracked or build file never gets in), tests reduced to the three fixtures.
archive() {
  local dest="$1"
  mkdir -p "$dest"
  git ls-files -z swift/TimeTugKit | while IFS= read -r -d '' f; do
    case "$f" in
      swift/TimeTugKit/Tests/TimeTugKitTests/*)
        name="${f##*/}"; keep=0
        for k in "${fixtures[@]}"; do [ "$name" = "$k" ] && keep=1; done
        [ "$keep" = 1 ] || continue ;;
    esac
    mkdir -p "$dest/$(dirname "$f")"
    cp "$f" "$dest/$f"
  done
  pkg="$dest/swift/TimeTugKit"
  # Like scripts/dev/swift-test.sh: the binary target must be a path inside the package tree, so the release XCFramework
  # passed in is copied next to the package and Package.swift is pointed at the copy.
  cp -R "$xcf" "$dest/TimeTugEngineFFI.xcframework"
  sed -i.bak 's|../../build/TimeTugEngineFFI.xcframework|../../TimeTugEngineFFI.xcframework|' "$pkg/Package.swift"
  rm -f "$pkg/Package.swift.bak"
  grep -q '"../../TimeTugEngineFFI.xcframework"' "$pkg/Package.swift" || fail "Package.swift does not point at the XCFramework"
  # Verify the archive.
  local got want
  got=$(cd "$pkg/Tests/TimeTugKitTests" && ls | sort | tr '\n' ' ')
  want=$(printf '%s\n' "${fixtures[@]}" | sort | tr '\n' ' ')
  [ "$got" = "$want" ] || fail "wrong test files in the archive: '$got' (want '$want')"
  [ -f "$pkg/Sources/TimeTugKitGenerated/TimeTugKitGenerated.swift" ] || fail "archive lacks the generated Swift"
  grep -q 'newWithLocalDecisionProvider' "$pkg/Sources/TimeTugKitGenerated/TimeTugKitGenerated.swift" \
    || fail "the committed generated Swift lacks newWithLocalDecisionProvider"
  grep -q 'newWithRuntimeProviders' "$pkg/Sources/TimeTugKitGenerated/TimeTugKitGenerated.swift" \
    || fail "the committed generated Swift lacks newWithRuntimeProviders"
  if grep -rnE 'newForTesting|advanceClock|test-clock' "$pkg/Sources" "$pkg/Tests" >/dev/null; then
    grep -rnE 'newForTesting|advanceClock|test-clock' "$pkg/Sources" "$pkg/Tests" >&2
    fail "test-clock glue is present in the archive"
  fi
}

# --- Negative control: no constructor, so the fixtures must not compile or link. -------------------------------------------
red="$work/red"
archive "$red"
gen="$red/swift/TimeTugKit/Sources/TimeTugKitGenerated/TimeTugKitGenerated.swift"
sed -i.bak 's/newWithLocalDecisionProvider/removedForRedControl/g' "$gen"; rm -f "$gen.bak"
grep -q removedForRedControl "$gen" || fail "the RED control did not edit the copy"
echo "swift-decision-smoke: RED control (constructor removed from a copy) ..."
set +e
(cd "$red/swift/TimeTugKit" && swift build -c release --build-tests) >"$work/red.log" 2>&1
red_status=$?
set -e
if [ "$red_status" -eq 0 ]; then
  tail -20 "$work/red.log" >&2
  fail "RED control: the fixtures built without the constructor (the smoke would prove nothing)"
fi
grep -qE 'newWithLocalDecisionProvider|removedForRedControl' "$work/red.log" \
  || { tail -20 "$work/red.log" >&2; fail "RED control failed, but not on the missing constructor"; }
echo "swift-decision-smoke: RED control failed as required: $(grep -m1 -E "error: .*(newWithLocalDecisionProvider|removedForRedControl)" "$work/red.log" | sed "s|$work||" | cut -c1-200)"
rm -rf "$red"   # restore: the intact archive below is built fresh from the tracked files

# --- Green run. ------------------------------------------------------------------------------------------------------------
green="$work/green"
archive "$green"
log="$work/green.log"
echo "swift-decision-smoke: release run, --no-parallel ..."
set +e
(cd "$green/swift/TimeTugKit" && TT_SERIAL_GLOBAL_ASSERTIONS=1 swift test -c release --no-parallel) >"$log" 2>&1
status=$?
set -e
cat "$log"
[ "$status" -eq 0 ] || fail "swift test exited $status"
# Every expected test must have run (a skipped or filtered test is not a pass).
for t in legacyConstruction typedConstruction bridgeConstruction bridgeRoundTrip bridgeChoices bridgeNoSend bridgeRedaction \
         bridgeCancellation bridgeCancellationNeedsTheAcknowledgment bridgeIsolation bridgeQueuedBeforeGeneration \
         bridgeQueuedWorkWithoutTheGuardGeneratesButIsDiscarded bridgeBlockingProviderDoesNotStallTheEngine \
         bridgeNeverReturningProviderIsShutDownWithoutWaiting bridgeHandlesDrain \
         runtimeProviderRoundTrip runtimeProviderNoSendBeforeOptIn runtimeProviderRemovalCancelsAndDiscardsLateAnswers \
         runtimeProviderErrorsAreThrown runtimeProviderRemovalReportsDurability; do
  grep -Eq "Test $t\(.*\) (with [0-9]+ test cases )?passed" "$log" || fail "expected test did not pass: $t"
done
grep -Eq 'Test bridgeHandlesDrain.*(skipped|disabled)' "$log" && fail "bridgeHandlesDrain was skipped"
grep -q 'Test run with [0-9]* tests\? .*passed' "$log" || fail "no Swift Testing summary line"
if grep -qE 'Issue recorded|✘' "$log"; then fail "the run recorded issues"; fi
echo "swift-decision-smoke: OK ($(grep -m1 'Test run with' "$log"))"
