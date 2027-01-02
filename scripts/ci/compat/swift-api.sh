#!/usr/bin/env bash
# Compares the public Swift API of the hand-written TimeTugKit layer and of TimeTugKitGenerated (which TimeTugKit
# re-exports, so apps use its types directly) with a baseline release, using swift-api-digester directly.
#
# `swift package diagnose-api-breaking-changes --products TimeTugKit` compares only the product's own target, and
# `--targets TimeTugKit TimeTugKitGenerated` still skips TimeTugKitGenerated: SwiftPM only compares targets that
# were in a library product in the baseline package, and older releases list only TimeTugKit in the product.
#
# Usage: scripts/ci/compat/swift-api.sh BASELINE
#   BASELINE  the release tag (or commit) to compare with. The public API may only gain; an accepted break is a line
#             in scripts/ci/compat/swift-api-allowlist.txt (the exact diagnostic text), reviewed in the pull request.
# The `swift-bindings` job of ci.yml runs this after building build/TimeTugEngineFFI.xcframework.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
baseline="${1:?usage: swift-api.sh BASELINE}"
allowlist="$root/scripts/ci/compat/swift-api-allowlist.txt"
cd "$root"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

fail() { echo "::error::$*" >&2; exit 1; }

build() { # PACKAGE_DIR
  if ! swift build --package-path "$1" > "$work/build.log" 2>&1; then
    cat "$work/build.log" >&2
    fail "swift build failed for $1"
  fi
}

echo "Building the current package"
build "$root"
current_bin="$(swift build --package-path "$root" --show-bin-path)"

echo "Building baseline $baseline"
mkdir -p "$work/baseline"
git archive "$baseline" | tar -x -C "$work/baseline" \
  || fail "cannot extract baseline $baseline (is the tag fetched?)"
build "$work/baseline"
baseline_bin="$(swift build --package-path "$work/baseline" --show-bin-path)"

modules_dir() { # BIN_PATH: SwiftPM uses Modules/ with the native build system and BIN_PATH with SwiftBuild
  if [ -d "$1/Modules" ]; then printf '%s\n' "$1/Modules"; else printf '%s\n' "$1"; fi
}

headers_dir() { # SEARCH_ROOT
  local found
  found="$(find "$1" -path '*/TimeTugEngineFFI.xcframework/macos*/Headers/module.modulemap' -print -quit 2>/dev/null)"
  [ -n "$found" ] || fail "no macOS TimeTugEngineFFI headers under $1"
  dirname "$found"
}

current_modules="$(modules_dir "$current_bin")"
baseline_modules="$(modules_dir "$baseline_bin")"
current_headers="$(headers_dir "$root/build/TimeTugEngineFFI.xcframework")"
baseline_headers="$(headers_dir "$work/baseline/.build")"

sdk="$(xcrun --show-sdk-path --sdk macosx)"
digester="$(xcrun --find swift-api-digester)"
target="$(uname -m)-apple-macos14.0"

# swift-api-digester exits 0 when it cannot load a module and then reports every baseline symbol as removed, so a
# failed run is detected from its output.
run_digester() { # LOG COMMAND...
  local log="$1"; shift
  if ! "$@" > "$log" 2>&1; then cat "$log" >&2; return 1; fi
  if grep -qE 'Failed to load module|error:|error generated' "$log"; then cat "$log" >&2; return 1; fi
}

failed=0
for module in TimeTugKit TimeTugKitGenerated; do
  baseline_json="$work/$module-baseline.json"
  if ! run_digester "$work/$module-dump.log" "$digester" -dump-sdk -module "$module" -o "$baseline_json" \
      -sdk "$sdk" -target "$target" -I "$baseline_modules" \
      -Xcc "-fmodule-map-file=$baseline_headers/module.modulemap" -Xcc "-I$baseline_headers"; then
    echo "::error::could not dump the baseline API of $module from $baseline" >&2
    failed=1
    continue
  fi
  python3 -c 'import json, sys; sys.exit(0 if json.load(open(sys.argv[1])).get("ABIRoot", {}).get("children") else 1)' \
    "$baseline_json" \
    || fail "the baseline API of $module from $baseline is missing or has no symbols"

  log="$work/$module-diff.log"
  if ! run_digester "$log" "$digester" -diagnose-sdk -module "$module" -baseline-path "$baseline_json" \
      -sdk "$sdk" -target "$target" -I "$current_modules" \
      -Xcc "-fmodule-map-file=$current_headers/module.modulemap" -Xcc "-I$current_headers" \
      -breakage-allowlist-path "$allowlist" \
      -serialize-diagnostics-path "$work/$module.dia"; then
    echo "::error::could not compare the API of $module with $baseline" >&2
    failed=1
    continue
  fi

  if grep -q 'API breakage:' "$log"; then
    count="$(grep -c 'API breakage:' "$log")"
    echo "$count breaking change(s) detected in $module since $baseline:"
    grep 'API breakage:' "$log" | sed 's/^.*: warning: //; s/ \[#api-digester-breaking-change\]$//; s/^/  💔 /'
    echo '  A removal or change needs the label semver:major; an accepted additive change goes in scripts/ci/compat/swift-api-allowlist.txt (AGENTS.md, "Backward compatibility").'
    failed=1
  else
    echo "No breaking changes detected in $module"
  fi
done

exit "$failed"
