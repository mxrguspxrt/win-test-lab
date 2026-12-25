#!/usr/bin/env bash
# run-all.sh - thin copies end to end on real VMs, every result checked; stops at the first
# failure. The same commands as README.md, one after the other.
#
#   examples/envs/build.sh                         # once: out/whereami.exe (and out32/ for 2003)
#   examples/envs/run-all.sh single-2019           # or single-2003, single-2022, ... or 2019 (AD)
#   examples/envs/run-all.sh single-2019 --rename  # the same with every machine renamed
#
# It builds LAB if it is not built, makes the thin copy LAB-demo (with --rename: every machine
# renamed to <KEY>-DEMO), runs whereami.exe in it and in LAB itself at the same time (each must
# know which one it is and have its computer name), stops it, resets it to its saved state, and
# deletes it. LAB's unsaved changes are discarded (wtl test --reset) and it is reset at the end.
# WTL=path/to/wtl uses another wtl than the one on the PATH.
set -uo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
wtl=${WTL:-wtl}
lab=${1:-}
rename=${2:-}
[ -z "$rename" ] || [ "$rename" = --rename ] || { echo "usage: run-all.sh LAB [--rename]"; exit 2; }
case $lab in
  single-2003) cfg=$here/whereami-2003.json; exe=$here/out32/whereami.exe ;;
  2019) cfg=$here/whereami-ad.json; exe=$here/out/whereami.exe ;;
  single-*) cfg=$here/whereami.json; exe=$here/out/whereami.exe ;;
  *) echo "usage: run-all.sh LAB    (a single-<os> lab, e.g. single-2019, or 2019 for the AD lab)"; exit 2 ;;
esac
copy=$lab-demo
logs=$(mktemp -d "${TMPDIR:-/tmp}/wtl-envs-XXXXXX")
step() { echo; echo "=== $*"; }
fail() { echo; echo "FAIL: $*"; echo "(logs: $logs)"; exit 1; }
state_dir=$("$wtl" home | awk '$1 == "state_dir" { print $2 }')
# a lab's id (WTL_ENVIRONMENT_ID), from its 0-state.json
id_of() { sed -n 's/.*"id": *"\([0-9a-f]*\)".*/\1/p' "$state_dir/$1/0-state.json" 2>/dev/null; }
in_list() { "$wtl" list | awk -v n="$1" '$1 == n' | grep -q .; }
last_test() { "$wtl" status --lab "$1" | sed -n 's/^  last test: //p'; }

# whereami.exe must say RESULT OK in every step of the test behind LOG, and result.json must
# carry the expected lab and id, and the run id of its results folder
check_run() { # NAME ID LOG
  local name=$1 id=$2 log=$3 res steps oks
  grep -q 'ALL STEPS OK' "$log" || fail "the test in $name did not pass (see $log)"
  res=$(last_test "$name")
  [ -f "$res/result.json" ] || fail "$name: no result.json"
  grep -q "\"environment\": \"$name\"" "$res/result.json" || fail "$name: result.json names another lab"
  grep -q "\"id\": \"$id\"" "$res/result.json" || fail "$name: result.json has another id"
  grep -q "\"run_id\": \"$(basename "$res")\"" "$res/result.json" || fail "$name: result.json's run_id is not its folder's name"
  steps=$(ls "$res"/*/step*out.txt | wc -l)
  oks=$(cat "$res"/*/step*out.txt | grep -c '^RESULT OK')
  for f in "$res"/*/step*out.txt; do echo "  $(basename "$(dirname "$f")") $(basename "$f"): $(grep '^RESULT' "$f")"; done
  [ "$steps" -gt 0 ] && [ "$oks" -eq "$steps" ] || fail "$name: $oks of $steps steps said RESULT OK"
}

[ -f "$exe" ] || fail "no $exe: run examples/envs/build.sh first"

step "1. build $lab (nothing to do when it is built)"
"$wtl" build --lab "$lab" > "$logs/build.log" 2>&1 || fail "wtl build --lab $lab failed (see $logs/build.log)"
tail -1 "$logs/build.log"
"$wtl" status --lab "$lab" > "$logs/status-lab.log" 2>&1 || fail "wtl status --lab $lab failed"
machine=$(awk '$2 == "single" || $2 == "member" { print $1; exit }' "$logs/status-lab.log")
dcm=$(awk '$2 == "dc" { print $1; exit }' "$logs/status-lab.log")
keys=$(awk '$2 == "single" || $2 == "member" || $2 == "dc" { print $1 }' "$logs/status-lab.log")
[ -n "$machine" ] || fail "no machine in wtl status --lab $lab"
# the computer names to expect: the lab keeps its own; with --rename the copy's are <KEY>-DEMO
host_lab=$machine; host_lab_dc=$dcm; host_copy=$machine; host_copy_dc=$dcm
renames=()
if [ -n "$rename" ]; then
  for k in $keys; do renames+=(--rename-machine "$k=$(echo "$k-DEMO" | tr a-z A-Z)"); done
  host_copy=$(echo "$machine-DEMO" | tr a-z A-Z)
  [ -n "$dcm" ] && host_copy_dc=$(echo "$dcm-DEMO" | tr a-z A-Z)
fi

step "2. a thin copy of $lab: $copy${rename:+, every machine renamed}"
"$wtl" delete --lab "$copy" > /dev/null 2>&1
made=$("$wtl" copy-thin --lab "$lab" --name "$copy" --note "whereami demo" "${renames[@]}" 2> "$logs/copy.log") ||
  fail "wtl copy-thin --lab $lab failed (see $logs/copy.log)"
[ "$made" = "$copy" ] || fail "wtl copy-thin printed \"$made\", expected $copy"
grep "a thin copy of\|LAB_RENAMED\|expires" "$logs/copy.log" | grep -v "\[guest\]"
id=$(id_of "$copy")
lab_id=$(id_of "$lab")
[ ${#id} -eq 8 ] || fail "no id for $copy"
[ ${#lab_id} -eq 8 ] || fail "no id for $lab"
[ "$id" != "$lab_id" ] || fail "$copy and $lab have the same id"

step "3. wtl list: $copy is there, a copy of $lab, off, no unsaved changes, with its note"
"$wtl" list | tee "$logs/list.log"
grep -Eq "^$copy +$lab +off +none .*whereami demo" "$logs/list.log" || fail "wtl list does not show $copy off, saved, with its note"

step "4. wtl status: the copy, and one machine of it"
"$wtl" status --lab "$copy" | tee "$logs/status.log"
grep -q "lab $copy (a thin copy of $lab; id $id)" "$logs/status.log" || fail "wtl status --lab $copy does not say what it is"
grep -q "off, no unsaved changes" "$logs/status.log" || fail "$copy has unsaved changes right after copy-thin"
"$wtl" status --lab "$copy" --on "$machine" | tee "$logs/status-machine.log"
grep -q "^  $machine " "$logs/status-machine.log" || fail "wtl status --lab $copy --on $machine does not show $machine"
if [ -n "$rename" ]; then
  grep -q "computer name $host_copy" "$logs/status-machine.log" || fail "$copy's $machine is not called $host_copy"
fi

# SYSTEM steps see the step variables only in a lab built by wtl 0.3+ (its SYSTEM worker)
sysvars=""
grep -q '"step-env"' "$state_dir/$lab/0-state.json" 2>/dev/null && sysvars="--vars"

step "5. whereami.exe in $copy (id $id) and in $lab (id $lab_id), at the same time"
WTL_EXPECT_ENV=$copy WTL_EXPECT_ID=$id WTL_EXPECT_HOST=$host_copy WTL_EXPECT_HOST_DC=$host_copy_dc WTL_SYSTEM_VARS=$sysvars \
  "$wtl" test --config "$cfg" --lab "$copy" > "$logs/test-copy.log" 2>&1 &
a=$!
WTL_EXPECT_ENV=$lab WTL_EXPECT_ID=$lab_id WTL_EXPECT_HOST=$host_lab WTL_EXPECT_HOST_DC=$host_lab_dc WTL_SYSTEM_VARS=$sysvars \
  "$wtl" test --config "$cfg" --lab "$lab" --reset > "$logs/test-lab.log" 2>&1 &
b=$!
wait $a
wait $b
echo "in $copy:"
check_run "$copy" "$id" "$logs/test-copy.log"
echo "in $lab:"
check_run "$lab" "$lab_id" "$logs/test-lab.log"

step "6. wtl stop, then wtl reset: $copy goes back to its saved state${rename:+, still renamed}"
"$wtl" stop --lab "$copy" > "$logs/stop.log" 2>&1 || fail "wtl stop --lab $copy failed (see $logs/stop.log)"
"$wtl" status --lab "$copy" | grep "^  built"
"$wtl" status --lab "$copy" | grep -q "off, unsaved changes" || fail "$copy lost its unsaved changes in wtl stop"
"$wtl" reset --lab "$copy" > "$logs/reset.log" 2>&1 || fail "wtl reset --lab $copy failed (see $logs/reset.log)"
"$wtl" status --lab "$copy" | grep "^  built"
"$wtl" status --lab "$copy" | grep -q "off, no unsaved changes" || fail "$copy has unsaved changes after wtl reset"
[ "$(id_of "$copy")" = "$id" ] || fail "$copy has another id after wtl reset"
if [ -n "$rename" ]; then
  "$wtl" status --lab "$copy" --on "$machine" | grep -q "computer name $host_copy" || fail "$copy's $machine is not $host_copy after wtl reset"
fi

step "7. wtl set: $copy never expires"
"$wtl" set --lab "$copy" --expires never > /dev/null 2>&1 || fail "wtl set --lab $copy --expires never failed"
"$wtl" list | grep -Eq "^$copy +$lab +off +none +[^ ]+ +never " || fail "wtl list does not show $copy as never expiring"
"$wtl" status --lab "$copy" | grep "never expires" || fail "wtl status --lab $copy does not say it never expires"

step "8. wtl delete --lab $copy"
"$wtl" delete --lab "$copy" 2>&1 | tee "$logs/delete.log"
in_list "$copy" && fail "$copy is still in wtl list"
"$wtl" status --lab "$copy" > /dev/null 2>&1 && fail "wtl status --lab $copy still works after wtl delete"
"$wtl" reset --lab "$lab" > /dev/null 2>&1

echo
echo "ALL CHECKS PASSED for $lab (logs: $logs)"
