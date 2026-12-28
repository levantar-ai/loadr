#!/usr/bin/env bash
# Check the models. Needs Java 11 or newer; TLC is downloaded once, and its checksum
# has to be right. `specs/tla/run.sh Coordination` only checks that one.
set -euo pipefail
cd "$(dirname "$0")"
version=1.7.4
sha256=936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88
jar=${XDG_CACHE_HOME:-$HOME/.cache}/loadr/tla2tools-$version.jar
if ! echo "$sha256  $jar" | sha256sum -c --quiet 2>/dev/null; then
  mkdir -p "$(dirname "$jar")"
  curl -sSfL -o "$jar" "https://github.com/tlaplus/tlaplus/releases/download/v$version/tla2tools.jar"
  echo "$sha256  $jar" | sha256sum -c --quiet
fi
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

check() { # config; the output goes to $work/out
  local model
  model=$(basename "$1"); model=${model%%.*}
  java -XX:+UseParallelGC -Xmx"${TLC_MEMORY:-3g}" -cp "$jar" tlc2.TLC -workers auto \
    -metadir "$(mktemp -d -p "$work")" -config "$1" "$model.tla" >"$work/out" 2>&1
}

bad=0
for config in "${1:-}"*.cfg; do
  if check "$config"; then
    echo "ok      $config: $(grep -oE '[0-9,]+ distinct states' "$work/out" | tail -1)"
  else
    echo "FAILED  $config"; cat "$work/out"; bad=1
  fi
done
# These leave out one part of a design. TLC has to find a counterexample: it exits with
# 10 to 13 for one, and with something else if the model itself is broken.
for config in broken/"${1:-}"*.cfg; do
  code=0; check "$config" || code=$?
  if ((code >= 10 && code <= 13)); then
    echo "ok      $config: refuted, as it has to be"
  else
    echo "FAILED  $config: exit $code instead of a counterexample"; cat "$work/out"; bad=1
  fi
done
exit $bad
