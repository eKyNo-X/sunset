#!/usr/bin/env bash
# audit.sh <package folder>: fails when a file of the package would not run on glibc 2.35, points at
# this machine, or names what must not be public; then checks the libraries resolve in a bare ubuntu:22.04.
set -uo pipefail
D="$(cd "${1:?package folder}" && pwd)"; bad=0
fail() { echo "audit: $*"; bad=1; }
while IFS= read -r f; do
  [ "$(head -c4 "$f" | od -An -c | tr -d ' ')" = 177ELF ] || continue
  n="${f#$D/}"
  g=$(objdump -T "$f" | grep -o 'GLIBC_2\.[0-9]*' | sort -uV | tail -1)
  x=$(objdump -T "$f" | grep -o 'GLIBCXX_3\.4\.[0-9]*' | sort -uV | tail -1)
  [ -n "$g" ] && [ "$(printf '%s\nGLIBC_2.35\n' "$g" | sort -V | tail -1)" != GLIBC_2.35 ] && fail "$n needs $g"
  [ -n "$x" ] && [ "$(printf '%s\nGLIBCXX_3.4.30\n' "$x" | sort -V | tail -1)" != GLIBCXX_3.4.30 ] && fail "$n needs $x"
  i=$(readelf -l "$f" 2>/dev/null | sed -n 's/.*interpreter: \(.*\)]/\1/p')
  [ -z "$i" ] || [ "$i" = /lib64/ld-linux-x86-64.so.2 ] || fail "$n interpreter $i"
  readelf -d "$f" | grep -E 'R(UN)?PATH' | grep -q -E '/nix|/home|/build' && fail "$n runpath: $(readelf -d "$f" | grep -E 'R(UN)?PATH')"
  [ "$n" = sunset ] && [ "$(readelf -d "$f" | sed -n 's/.*RUNPATH.*\[\(.*\)\]/\1/p')" != '$ORIGIN/lib' ] && fail "sunset runpath is not \$ORIGIN/lib"
  echo "  $n  ${g:-}  ${x:-}  $(du -h "$f" | cut -f1)"
done < <(find "$D" -type f)
# the words publish.sh refuses in the public tree (its last check, read from it: they are not written here) and
# this machine's store paths, in every file's strings, 8-bit and UTF-16; a match in mixed case
# (bytes of code that happen to spell a word) is not counted
pub="$(dirname "$0")/../../sunset/publish.sh"
pat=$(sed -n 's/.*grep -rIl -i -E "\(\/home[^"]*\)".*/\1/p' "$pub" 2>/dev/null)
[ -n "$pat" ] || fail "no word list (tools/sunset/publish.sh): strings not checked"
# NVIDIA's DLSS libraries (dlss/) are shipped unmodified: their own application profile names are not ours
hits=$(find "$D" -type f -not -path "$D/dlss/*" | while IFS= read -r f; do strings -a "$f"; strings -a -el "$f"; done \
  | grep -o -i -E "/nix/store${pat:+|$pat}" | grep -E '^([^A-Z]+|[^a-z]+|[A-Z][^A-Z]+)$' | sort | uniq -c | sort -rn | head -15)
[ -z "$hits" ] || { fail "strings that must not be public:"; echo "$hits"; }
miss=$(podman run --rm --network none -v "$D:/opt/sunset:ro" docker.io/library/ubuntu:22.04 \
  sh -c 'cd /opt/sunset && for f in sunset sunset-launcher lib/*.so*; do ldd -r "$f" 2>&1 | grep -E "not found|undefined symbol" | sed "s|^|$f: |"; done')
[ $? = 0 ] || fail "the bare ubuntu:22.04 check did not run"
[ -z "$miss" ] || fail "missing in bare ubuntu:22.04: $miss"
[ $bad = 0 ] && echo "audit: ok" || { echo "audit: FAILED"; exit 1; }
