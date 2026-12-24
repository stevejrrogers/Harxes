#!/bin/sh
# Kiểm tra quy tắc phụ thuộc tầng (SPEC.md mục 3.1).
# Chạy: sh tool/check_layers.sh  (CI gọi sau cargo test)
set -eu
cd "$(dirname "$0")/.."
fail=0

deps() { # deps <crate-dir> -> các dep harxes-* trong Cargo.toml
  grep -E '^\s*harxes-[a-z-]+\s*=' "crates/$1/Cargo.toml" \
    | sed -E 's/^\s*(harxes-[a-z-]+).*/\1/' || true
}

check() { # check <crate> <allowed regex (whole name)>
  crate="$1"; allowed="$2"
  for d in $(deps "$crate"); do
    if ! printf '%s' "$d" | grep -Eq "^(${allowed})$"; then
      echo "LAYER VIOLATION: crates/$crate depends on $d" >&2
      fail=1
    fi
  done
}

# core-domain: không phụ thuộc crate harxes nào, không runtime nặng
check core-domain ''
if grep -Eq '^\s*(tokio|reqwest|ratatui|crossterm|eframe)\s*=' crates/core-domain/Cargo.toml; then
  echo "LAYER VIOLATION: core-domain kéo runtime/UI dependency" >&2
  fail=1
fi

# app: chỉ core-domain
check app 'harxes-core-domain'

# infra-*: core-domain (+ app nếu cần port của app), không lẫn nhau, không cli
for c in infra-llm infra-shell infra-fs infra-auth infra-session infra-mcp infra-web; do
  check "$c" 'harxes-core-domain|harxes-app'
done

# cli: tự do (composition root)

[ "$fail" -eq 0 ] && echo "check_layers: OK"
exit "$fail"
