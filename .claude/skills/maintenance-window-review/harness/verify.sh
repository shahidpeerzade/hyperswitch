#!/usr/bin/env bash
# Pre-compile verification for the maintenance-window harness. Compiles nothing.
# Expects: harness at /harness (rw), Hyperswitch repo at /app (ro). Exits non-zero on any failed check.
set -u
FAIL=0
fail() { echo "CHECK FAILED: $*"; FAIL=1; }
EXPECTED_REV="f1c0ee2abdb56d0aec81c2bf13f2026ecaa010f6"

echo "== 1. Dependency resolution (cargo metadata --offline)"
if cargo metadata --offline --format-version 1 > /tmp/meta.json 2> /tmp/meta.err; then
  echo "resolution OK"
else
  cat /tmp/meta.err; fail "dependency resolution"; exit 1
fi

echo "== 2. Workspace inheritance and features (from cargo metadata)"
perl -MJSON::PP -e '
  local $/; open my $f, "<", "/tmp/meta.json" or die; my $m = decode_json(<$f>);
  my %pkg = map { $_->{id} => $_ } @{$m->{packages}};
  my %feat = map { $pkg{$_->{id}}{name} => $_->{features} } @{$m->{resolve}{nodes}};
  my $bad = 0;
  for my $p (sort { $a->{name} cmp $b->{name} } grep { $_->{name} =~ /^(mw_harness|api_models|common_utils|common_enums|common_types|euclid|cards|router_env|hyperswitch_masking)$/ } values %pkg) {
    printf "%-20s v%-8s edition=%s rust_version=%s source=%s\n", $p->{name}, $p->{version}, $p->{edition}, ($p->{rust_version} // "-"), ($p->{source} // "path");
    printf "%-20s features: [%s]\n", "", join(", ", @{$feat{$p->{name}} // []});
    if ($p->{name} ne "mw_harness" && $p->{name} ne "hyperswitch_masking") {
      if ($p->{edition} ne "2021") { print "  !! edition not inherited as 2021\n"; $bad = 1 }
      if (($p->{rust_version} // "") ne "1.94.1") { print "  !! rust-version not inherited as 1.94.1\n"; $bad = 1 }
    }
  }
  my %need = (api_models => "v1", common_utils => "v1");
  for my $n (keys %need) { unless (grep { $_ eq $need{$n} } @{$feat{$n} // []}) { print "  !! $n lacks feature $need{$n}\n"; $bad = 1 } }
  for my $n (qw(common_utils common_enums common_types hyperswitch_masking)) {
    if (grep { $_ eq "diesel" } @{$feat{$n} // []}) { print "  !! $n has diesel feature enabled\n"; $bad = 1 }
  }
  exit $bad;
' || fail "workspace inheritance / features"

echo "== 3. Forbidden crates in the resolved graph (normal + build + dev)"
perl -MJSON::PP -e '
  local $/; open my $f, "<", "/tmp/meta.json" or die; my $m = decode_json(<$f>);
  my %pkg = map { $_->{id} => $_ } @{$m->{packages}};
  my @names = map { $pkg{$_->{id}}{name} } @{$m->{resolve}{nodes}};
  printf "resolved packages: %d\n", scalar @names;
  my @forbidden = grep { /^(diesel|diesel_models|diesel_derives|async-bb8-diesel|storage_impl|router|hyperswitch_interfaces|prost-build|tonic-build|grpc-api-types|rust-grpc-client|unified-connector-service-.*)$/ } @names;
  print "FORBIDDEN: $_\n" for @forbidden;
  my @grpc_runtime = grep { /^(tonic|prost|prost-derive|opentelemetry-proto|opentelemetry-otlp)$/ } @names;
  print "note (runtime only, no protoc): $_\n" for sort @grpc_runtime;
  exit(@forbidden ? 1 : 0);
' || fail "forbidden crates present"

echo "== 4. Lockfile comparison against /app/Cargo.lock (name, version, source, checksum)"
trip() { tr -d '\r' < "$1" | awk '/^\[\[package\]\]/{if(n)print n" "v" "s" "c; n=v=s=c=""} /^name = /{n=$3} /^version = /{v=$3} /^source = /{s=$3} /^checksum = /{c=$3} END{if(n)print n" "v" "s" "c}' | sort -u; }
trip /harness/Cargo.lock | grep -v '^"mw_harness" ' > /tmp/h.txt
trip /app/Cargo.lock > /tmp/r.txt
echo "harness lock packages (excluding mw_harness): $(wc -l < /tmp/h.txt)"
echo "repo lock packages: $(wc -l < /tmp/r.txt)"
echo "harness entries matching repo exactly (name+version+source+checksum): $(comm -12 /tmp/h.txt /tmp/r.txt | wc -l)"
echo "  by kind: registry=$(grep -c ' "registry+' /tmp/h.txt) git=$(grep -c ' "git+' /tmp/h.txt) path(no source)=$(grep -vc ' "\(registry\|git\)+' /tmp/h.txt)"
comm -23 /tmp/h.txt /tmp/r.txt > /tmp/missing.txt
echo "mismatches: $(wc -l < /tmp/missing.txt)"
if [ -s /tmp/missing.txt ]; then echo "Entries NOT in repo lock:"; cat /tmp/missing.txt; fail "lock entries differ from repo lock"; else echo "all harness lock entries exist identically in the repo lock"; fi
if grep -q '^\[\[patch.unused\]\]' /harness/Cargo.lock; then fail "patch reported as unused in harness lock"; else echo "no [[patch.unused]] entries"; fi

echo "== 5. Git patch revision"
grep -A3 '^name = "hyperswitch_masking"' /harness/Cargo.lock
SRC=$(awk '/^name = "hyperswitch_masking"/{f=1} f&&/^source = /{print $3; exit}' /harness/Cargo.lock | tr -d '"')
echo "source: $SRC"
case "$SRC" in
  "git+https://github.com/juspay/framework-libs-rs?rev=${EXPECTED_REV}#${EXPECTED_REV}") echo "patch resolves to exact rev ${EXPECTED_REV}";;
  *) fail "hyperswitch_masking source is not rev ${EXPECTED_REV}";;
esac

echo "== 6. Harness manifest and lints parse"
cargo metadata --offline --format-version 1 --no-deps > /dev/null && echo "harness manifest including [lints] parses OK" || fail "harness manifest"

echo "== RESULT: $([ $FAIL -eq 0 ] && echo ALL CHECKS PASSED || echo CHECKS FAILED)"
exit $FAIL
