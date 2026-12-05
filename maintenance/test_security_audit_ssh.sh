#!/usr/bin/env bash
# Tests for SSH identity key classification in security-audit.sh.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/../" && pwd)"
AUDIT="$SCRIPT_DIR/security-audit.sh"

TMP="$(mktemp -d "${TMPDIR:-/tmp}/ssh-audit-test.XXXXXX")"
export LOG_DIR="$TMP/logs"
mkdir -p "$LOG_DIR"
# shellcheck source=/dev/null
source "$AUDIT"

PASS=0
FAIL=0

reset_audit_counts() {
    COUNT_OK=0
    COUNT_WARN=0
    COUNT_FAIL=0
    COUNT_SKIP=0
    COUNT_CLASSICAL=0
    AUDIT_EXIT=0
    STATUS_MALWARE="skip"
    STATUS_PORTS="skip"
    STATUS_SUPPLY="skip"
    STATUS_CONFIG="skip"
    SECURITY_REPORT="$TMP/report.txt"
    : >"$SECURITY_REPORT"
}

assert_contains() {
    local hay="$1" needle="$2" name="$3"
    if [[ "$hay" == *"$needle"* ]]; then
        echo "PASS $name"
        PASS=$((PASS + 1))
        return 0
    fi
    echo "FAIL $name"
    echo "  missing: $needle"
    echo "  in: $hay"
    FAIL=$((FAIL + 1))
    return 0
}

assert_not_contains() {
    local hay="$1" needle="$2" name="$3"
    if [[ "$hay" != *"$needle"* ]]; then
        echo "PASS $name"
        PASS=$((PASS + 1))
        return 0
    fi
    echo "FAIL $name"
    echo "  unexpectedly found: $needle"
    echo "  in: $hay"
    FAIL=$((FAIL + 1))
    return 0
}

assert_eq() {
    local got="$1" want="$2" name="$3"
    if [[ "$got" == "$want" ]]; then
        echo "PASS $name"
        PASS=$((PASS + 1))
        return 0
    fi
    echo "FAIL $name (got $got want $want)"
    FAIL=$((FAIL + 1))
    return 0
}

make_key() {
    local type="$1" path="$2"
    shift 2
    ssh-keygen -t "$type" -N '' -f "$path" -C fixture -q "$@"
    rm -f "${path}.pub"
}

run_scan() {
    local dir="$1"
    reset_audit_counts
    TINFOIL_SSH_DIR="$dir" scan_config_ssh_keys >"$TMP/out.txt"
    cat "$TMP/out.txt"
}

test_ed25519_key_flagged_classical() {
    local dir="$TMP/ed25519"
    mkdir -p "$dir"
    make_key ed25519 "$dir/id_ed25519"
    run_scan "$dir"
    local out
    out=$(cat "$TMP/out.txt")
    assert_contains "$out" "classical (not post-quantum)" "test_ed25519_key_flagged_classical_phrase"
    assert_contains "$out" "ssh-ed25519" "test_ed25519_key_flagged_classical_alg"
    assert_contains "$out" "[c]" "test_ed25519_key_flagged_classical_level"
}

test_rsa_key_flagged_classical() {
    local dir="$TMP/rsa"
    mkdir -p "$dir"
    make_key rsa "$dir/id_rsa" -b 2048
    run_scan "$dir"
    local out
    out=$(cat "$TMP/out.txt")
    assert_contains "$out" "classical (not post-quantum)" "test_rsa_key_flagged_classical_phrase"
    assert_contains "$out" "ssh-rsa" "test_rsa_key_flagged_classical_alg"
    assert_contains "$out" "[c]" "test_rsa_key_flagged_classical_level"
}

test_ecdsa_key_flagged_classical() {
    local dir="$TMP/ecdsa"
    mkdir -p "$dir"
    make_key ecdsa "$dir/id_ecdsa" -b 256
    run_scan "$dir"
    local out
    out=$(cat "$TMP/out.txt")
    assert_contains "$out" "classical (not post-quantum)" "test_ecdsa_key_flagged_classical_phrase"
    assert_contains "$out" "ecdsa" "test_ecdsa_key_flagged_classical_alg"
    assert_contains "$out" "[c]" "test_ecdsa_key_flagged_classical_level"
}

test_unknown_key_type_not_classical() {
    local dir="$TMP/unknown"
    mkdir -p "$dir"
    printf '%s\n' 'ssh-unknown-alg AAAAC3NzaC1teXN0ZXJ5AAAAAQ== fixture' >"$dir/id_unknown.pub"
    run_scan "$dir"
    local out
    out=$(cat "$TMP/out.txt")
    assert_contains "$out" "unknown ssh key type" "test_unknown_key_type_not_classical_label"
    assert_not_contains "$out" "classical (not post-quantum)" "test_unknown_key_type_not_classical_phrase"
    assert_not_contains "$out" "[c]" "test_unknown_key_type_not_classical_level"
}

test_classical_findings_keep_exit_0() {
    local dir="$TMP/exit0"
    mkdir -p "$dir"
    make_key ed25519 "$dir/id_ed25519"
    run_scan "$dir"
    local out
    out=$(cat "$TMP/out.txt")
    print_summary >/dev/null
    assert_eq "$AUDIT_EXIT" "0" "test_classical_findings_keep_exit_0"
    assert_eq "$COUNT_WARN" "0" "test_classical_findings_keep_exit_0_no_warn"
    assert_eq "$COUNT_FAIL" "0" "test_classical_findings_keep_exit_0_no_fail"
    [[ "$COUNT_CLASSICAL" -ge 1 ]]
    echo "PASS test_classical_findings_keep_exit_0_count"
    PASS=$((PASS + 1))
    : "$out"
}

test_pq_shaped_type_is_not_classical() {
    local dir="$TMP/pq"
    mkdir -p "$dir"
    printf '%s\n' 'ssh-mlkem768 AAAAC3NzaC1teXN0ZXJ5AAAAAQ== fixture' >"$dir/id_mlkem.pub"
    run_scan "$dir"
    local out
    out=$(cat "$TMP/out.txt")
    assert_not_contains "$out" "classical (not post-quantum)" "test_pq_shaped_type_is_not_classical"
    assert_contains "$out" "post-quantum key type" "test_pq_shaped_type_is_not_classical_label"
}

test_ed25519_key_flagged_classical
test_rsa_key_flagged_classical
test_ecdsa_key_flagged_classical
test_unknown_key_type_not_classical
test_classical_findings_keep_exit_0
test_pq_shaped_type_is_not_classical

rm -rf "$TMP"
echo "results pass=$PASS fail=$FAIL"
if [[ "$FAIL" -gt 0 ]]; then
    exit 1
fi
exit 0
