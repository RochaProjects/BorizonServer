#!/usr/bin/env bash
# Compila o BorizonLoader.jar (Java puro, sem dependências).
set -euo pipefail
out="${1:-BorizonLoader.jar}"
case "$out" in /*) ;; *) out="$PWD/$out" ;; esac
mkdir -p "$(dirname "$out")"
cd "$(dirname "$0")"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
javac -d "$tmp" BorizonLoader.java
printf 'Main-Class: BorizonLoader\n' > "$tmp/manifest.mf"
jar --create --file "$out" --manifest "$tmp/manifest.mf" -C "$tmp" .
echo "BorizonLoader.jar pronto: $out ($(stat -c%s "$out") bytes)"
