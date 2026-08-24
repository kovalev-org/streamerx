#!/usr/bin/env bash
# Build the web GUI into ONE self-contained HTML file.
#
# The page is authored as web/index.html with a `__WASM_BASE64__` placeholder.
# This compiles the crate's pure half to WebAssembly and inlines it, so the
# result has no external requests at all — no script, no font, no wasm fetch.
# That matters beyond tidiness: the page is meant to be opened from a file or
# a static host, and a WebHID app that needs a network round-trip to start is
# a WebHID app that stops working when the network does.
#
#   ./web/build.sh [output.html]
#
# Default output: web/dist/streamerx.html
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
root=$(dirname "$here")
out=${1:-"$here/dist/streamerx.html"}
target=wasm32-unknown-unknown
wasm="$root/target/$target/release/streamerx.wasm"

cd "$root"

# `--crate-type cdylib` is a CARGO flag here, not a rustc one passed after
# `--`: after the separator Cargo still adds its own `--crate-type rlib` and
# you get an rlib and no .wasm at all.
#
# `--no-default-features` drops the hidraw transport, leaving the pure half —
# the ValueTree codec, TYPE{n} addressing, the DSP curves, VoxLab, the profiles
# and the measured fader taper. There are no dependencies and no wasm-bindgen:
# the page owns WebHID in JavaScript and calls plain `extern "C"` exports.
echo "==> cargo rustc --target $target"
cargo rustc --release --target "$target" --no-default-features --lib --crate-type cdylib

[ -f "$wasm" ] || { echo "error: $wasm was not produced" >&2; exit 1; }
raw=$(stat -c%s "$wasm" 2>/dev/null || stat -f%z "$wasm")

# `-all` enables every wasm feature rather than naming them one at a time.
# It used to pass only `--enable-bulk-memory`, and rustc emits more than that:
# an older wasm-opt then failed validation with "all used features should be
# allowed". Because the call was chained with `&&`, the failure was swallowed,
# the `mv` was skipped, and the UNOPTIMISED module shipped — silently, after
# the "==> wasm-opt -Oz" line had already been printed. CI did that for the
# whole of v0.2.0: 37 KB of avoidable base64 in the released page.
#
# So: a wasm-opt that is present and FAILS is now a hard error. Absent is fine
# (a contributor without binaryen still gets a working page, just larger) — but
# a broken optimiser means a broken toolchain, and that must not be quiet.
if command -v wasm-opt >/dev/null 2>&1; then
  echo "==> wasm-opt -Oz -all"
  if ! wasm-opt -Oz -all "$wasm" -o "$wasm.opt"; then
    echo "error: wasm-opt failed — refusing to ship an unoptimised page silently" >&2
    echo "       (binaryen $(wasm-opt --version 2>&1 | head -1) may be too old)" >&2
    exit 1
  fi
  mv "$wasm.opt" "$wasm"
else
  echo "==> wasm-opt not found, shipping unoptimised (install binaryen to shrink)"
fi
opt=$(stat -c%s "$wasm" 2>/dev/null || stat -f%z "$wasm")

echo "==> inlining"
mkdir -p "$(dirname "$out")"
# The base64 goes through a FILE, not `awk -v`: Linux caps a single argument at
# 128 KB (MAX_ARG_STRLEN) and this is ~200 KB, so passing it as an argument
# fails with "Argument list too long" however much room `getconf ARG_MAX` says
# there is. Its alphabet is [A-Za-z0-9+/=] — no `&`, no backslash — so it needs
# no escaping as a gsub replacement.
b64file=$(mktemp)
trap 'rm -f "$b64file"' EXIT
base64 -w0 "$wasm" > "$b64file" 2>/dev/null || base64 "$wasm" | tr -d '\n' > "$b64file"
awk -v f="$b64file" '
  NR == 1 { while ((getline line < f) > 0) b = b line }
  { gsub(/__WASM_BASE64__/, b); print }
' "$here/index.html" > "$out"

if grep -q '__WASM_BASE64__' "$out"; then
  echo "error: the placeholder survived — the page would refuse to start" >&2
  exit 1
fi
# A page that still references a private path would leak one into the release.
#
# KEEP THIS PATTERN WIDE. It listed only the four directories that happened to
# be on someone's mind once, reported the source clean, and four references
# survived — one of them to the vendor's copyrighted user guides. Every private
# directory belongs here, and HT00 catches the unit's serial number.
private='notes/|tools/|evidence/|reference/|vendor/|vm/|wine/|CLAUDE\.md|HT00'
if grep -qE "$private" "$out"; then
  echo "error: the built page references a private path" >&2
  grep -nE "$private" "$out" >&2
  exit 1
fi

size=$(stat -c%s "$out" 2>/dev/null || stat -f%z "$out")
printf '==> %s\n    wasm %s B -> %s B optimised -> %s B inlined page\n' \
  "$out" "$raw" "$opt" "$size"
