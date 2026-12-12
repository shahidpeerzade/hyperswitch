#!/usr/bin/env bash
# Demo: connector maintenance windows against a locally running router built from this branch.
#
# STATUS: written from the source, NEVER RUN. No router build containing this change has
# completed yet, so this script has not been executed against one.
#
# Needs: a router built from this branch, using config/docker_compose.toml or a config with the
# same dummy-connector and [open_router] settings (see the README), plus curl and jq.
# The prebuilt upstream images do NOT contain this change, so against them the demo would show
# no maintenance-window effect (payments 2 and 3 below would then report FAIL).
#
# What it does, in a fresh merchant created for this run only:
#   1. Creates a merchant (default profile), an API key, and two dummy connector accounts:
#      fauxpay and stripe_test.
#   2. Creates and activates priority routing [fauxpay, stripe_test].
#   3. Makes four card payments and prints the connector that processed each:
#        a. no maintenance config                       -> expect fauxpay
#        b. fauxpay in a maintenance window              -> expect stripe_test (demoted)
#        c. both accounts in a maintenance window        -> expect fauxpay (original order kept)
#        d. maintenance config deleted                   -> expect fauxpay
#   4. Cleans up what the API can delete, and lists what it cannot.
#
# The window is computed from this machine's UTC clock; the router uses its own clock, so the two
# must agree to within a couple of minutes.
#
# Usage:  bash scripts/maintenance-window-demo.sh
# Env:    HS_BASE_URL       (default http://localhost:8080)
#         HS_ADMIN_API_KEY  (default test_admin, the dev key in config/docker_compose.toml)
set -euo pipefail

BASE_URL="${HS_BASE_URL:-http://localhost:8080}"
ADMIN_KEY="${HS_ADMIN_API_KEY:-test_admin}"

for tool in curl jq; do
  command -v "$tool" >/dev/null || { echo "error: $tool is required" >&2; exit 1; }
done

# A new merchant per run, so repeated runs never touch earlier data or other merchants.
MERCHANT_ID="mw_demo_$(date -u +%Y%m%d%H%M%S)_${RANDOM}"

PROFILE_ID="" API_KEY="" KEY_ID="" FAUXPAY_MCA="" STRIPE_TEST_MCA="" ROUTING_ID=""
CONFIG_KEY="" CONFIG_CREATED=false MERCHANT_CREATED=false
PAYMENT_IDS=()
FAILURES=0

# call METHOD PATH AUTH_HEADER [JSON_BODY] -> prints the response body; fails on a non-2xx status.
call() {
  local method="$1" path="$2" auth="$3" body="${4:-}" out status
  if [ -n "$body" ]; then
    out=$(curl -sS -X "$method" "$BASE_URL$path" -H 'Content-Type: application/json' \
      -H "$auth" -d "$body" -w $'\n%{http_code}')
  else
    out=$(curl -sS -X "$method" "$BASE_URL$path" -H "$auth" -w $'\n%{http_code}')
  fi
  status="${out##*$'\n'}"
  out="${out%$'\n'*}"
  if [ "${status:0:1}" != "2" ]; then
    echo "error: $method $path returned HTTP $status: $out" >&2
    return 1
  fi
  printf '%s' "$out"
}

admin() { call "$1" "$2" "Authorization: admin-api-key=$ADMIN_KEY" "${3:-}"; }
merchant() { call "$1" "$2" "api-key: $API_KEY" "${3:-}"; }

cleanup() {
  set +e
  echo
  echo "== Cleanup"
  if $CONFIG_CREATED; then
    admin DELETE "/configs/$CONFIG_KEY" >/dev/null && echo "deleted config $CONFIG_KEY"
  fi
  for mca in "$FAUXPAY_MCA" "$STRIPE_TEST_MCA"; do
    [ -n "$mca" ] || continue
    admin DELETE "/account/$MERCHANT_ID/connectors/$mca" >/dev/null && echo "deleted connector account $mca"
  done
  if [ -n "$KEY_ID" ]; then
    admin DELETE "/api_keys/$MERCHANT_ID/$KEY_ID" >/dev/null && echo "revoked API key $KEY_ID"
  fi
  if $MERCHANT_CREATED; then
    admin DELETE "/accounts/$MERCHANT_ID" >/dev/null && echo "deleted merchant account $MERCHANT_ID"
  fi
  echo
  echo "Not deleted (the API has no delete for these, or the merchant delete does not remove them):"
  [ -n "$PROFILE_ID" ] && echo "  - business profile $PROFILE_ID"
  [ -n "$ROUTING_ID" ] && echo "  - routing algorithm $ROUTING_ID (still recorded as the profile's active algorithm)"
  [ ${#PAYMENT_IDS[@]} -gt 0 ] && echo "  - payments and their attempts: ${PAYMENT_IDS[*]}"
  echo "  These belong only to merchant $MERCHANT_ID, created for this run."
}
trap cleanup EXIT

hhmm() { printf '%02d:%02d' $(( ($1 + 1440) % 1440 / 60 )) $(( ($1 + 1440) % 1440 % 60 )); }

windows_json() { # windows_json MCA_ID... -> config value covering the current UTC minute
  local now start end
  now=$(( 10#$(date -u +%H) * 60 + 10#$(date -u +%M) ))
  start=$(hhmm $(( now - 2 )))
  end=$(hhmm $(( now + 10 )))
  printf '%s\n' "$@" | jq -R . | jq -sc --arg s "$start" --arg e "$end" \
    '{windows: map({merchant_connector_id: ., start_utc: $s, end_utc: $e})}'
}

pay() { # pay LABEL EXPECTED_CONNECTOR
  local label="$1" expected="$2" resp connector result
  resp=$(merchant POST /payments "$(jq -n --arg profile "$PROFILE_ID" '{
    amount: 1000, currency: "USD", confirm: true, capture_method: "automatic",
    profile_id: $profile, payment_method: "card", payment_method_type: "credit",
    payment_method_data: {card: {card_number: "4242424242424242", card_exp_month: "03",
      card_exp_year: "2030", card_holder_name: "Demo Customer", card_cvc: "737"}},
    billing: {address: {line1: "1 Demo St", city: "San Francisco", zip: "94122",
      country: "US", first_name: "Demo", last_name: "Customer"}}
  }')")
  PAYMENT_IDS+=("$(jq -r .payment_id <<<"$resp")")
  connector=$(jq -r '.connector // "none"' <<<"$resp")
  if [ "$connector" = "$expected" ]; then result=PASS; else result=FAIL; FAILURES=$((FAILURES + 1)); fi
  printf '%-48s connector=%-12s expected=%-12s status=%s attempts=%s  %s\n' "$label" \
    "$connector" "$expected" "$(jq -r .status <<<"$resp")" "$(jq -r .attempt_count <<<"$resp")" "$result"
}

echo "== Router at $BASE_URL"
curl -sS -f "$BASE_URL/health" >/dev/null || { echo "error: router not reachable" >&2; exit 1; }

echo "== Setup (merchant $MERCHANT_ID)"
resp=$(admin POST /accounts "$(jq -n --arg id "$MERCHANT_ID" \
  '{merchant_id: $id, merchant_name: "Maintenance window demo"}')")
MERCHANT_CREATED=true
PROFILE_ID=$(jq -r '.default_profile // empty' <<<"$resp")
[ -n "$PROFILE_ID" ] || { echo "error: no default_profile in merchant response" >&2; exit 1; }

resp=$(admin POST "/api_keys/$MERCHANT_ID" \
  '{"name": "maintenance window demo", "expiration": "never"}')
API_KEY=$(jq -r .api_key <<<"$resp")
KEY_ID=$(jq -r .key_id <<<"$resp")

create_connector() { # create_connector NAME -> merchant_connector_id
  merchant POST "/account/$MERCHANT_ID/connectors" "$(jq -n --arg name "$1" --arg profile "$PROFILE_ID" '{
    connector_type: "payment_processor", connector_name: $name, connector_label: ($name + "_mw_demo"),
    profile_id: $profile, test_mode: true, disabled: false,
    connector_account_details: {auth_type: "HeaderKey", api_key: "dummy_key"},
    payment_methods_enabled: [{payment_method: "card", payment_method_types: [{
      payment_method_type: "credit", card_networks: ["Visa", "Mastercard"],
      minimum_amount: 100, maximum_amount: 99999999,
      recurring_enabled: true, installment_payment_enabled: false}]}]
  }')" | jq -r .merchant_connector_id
}
FAUXPAY_MCA=$(create_connector fauxpay)
STRIPE_TEST_MCA=$(create_connector stripe_test)
echo "connector accounts: fauxpay=$FAUXPAY_MCA stripe_test=$STRIPE_TEST_MCA"

resp=$(merchant POST /routing "$(jq -n --arg profile "$PROFILE_ID" \
  --arg a "$FAUXPAY_MCA" --arg b "$STRIPE_TEST_MCA" '{
    name: "mw demo priority", description: "fauxpay first, then stripe_test",
    profile_id: $profile,
    algorithm: {type: "priority", data: [
      {connector: "fauxpay", merchant_connector_id: $a},
      {connector: "stripe_test", merchant_connector_id: $b}]}
  }')")
ROUTING_ID=$(jq -r .id <<<"$resp")
merchant POST "/routing/$ROUTING_ID/activate" '{}' >/dev/null
echo "priority routing $ROUTING_ID active: fauxpay, stripe_test"

CONFIG_KEY="connector_maintenance_windows_$PROFILE_ID"

echo
echo "== Payments"
pay "a. no maintenance config" fauxpay

value=$(windows_json "$FAUXPAY_MCA")
admin POST /configs/ "$(jq -n --arg k "$CONFIG_KEY" --arg v "$value" '{key: $k, value: $v}')" >/dev/null
CONFIG_CREATED=true
echo "   config: $value"
pay "b. fauxpay in maintenance" stripe_test

value=$(windows_json "$FAUXPAY_MCA" "$STRIPE_TEST_MCA")
admin POST "/configs/$CONFIG_KEY" "$(jq -n --arg v "$value" '{value: $v}')" >/dev/null
echo "   config: $value"
pay "c. both in maintenance (original order kept)" fauxpay

admin DELETE "/configs/$CONFIG_KEY" >/dev/null
CONFIG_CREATED=false
pay "d. config deleted" fauxpay

echo
if [ "$FAILURES" -eq 0 ]; then
  echo "== Result: all 4 payments went to the expected connector"
else
  echo "== Result: $FAILURES of 4 payments went to an unexpected connector" >&2
  exit 1
fi
