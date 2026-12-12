# Decisions: connector maintenance-window routing

## What I built
Per-profile, daily UTC maintenance windows per merchant connector account (MCA), stored in
Hyperswitch's existing `configs` table. During a window, v1 routing moves the account behind the
others and drops it from the auto-retry list, as long as another usable connector remains.

**Why:** Hyperswitch fails over only after a failed attempt (GSM retry). Planned maintenance is known
in advance, and neither euclid rules (no time-of-day input) nor any health mechanism can express it.

## Key decisions
- **Two steps around execution planning.** Demote (stable partition) *before*
  `plan_payment_execution_after_routing`, so the first attempt goes elsewhere. Exclude from the
  `Retryable` list *after* it, because the mandate path drops connectors that cannot serve the
  mandate; excluding earlier could turn a payable MIT into a configuration error.
- **One maintenance set gates both steps**, not "did anything move": `[B, A]` with A in maintenance
  moves nothing, but A must still leave the retry list (found in design review, revision 3).
- **The first entry is never removed.** `routed_through` and the mandate reference were planned
  against it. If it is in maintenance, every connector is, and the payment proceeds in original order.
- **Fail open.** A missing, invalid or unreadable config means normal routing plus an error log.
- **Skipped** for straight-through routing (explicit merchant choice) and processor payment tokens
  (the token belongs to one processor).
- **No new endpoint or migration**: the existing admin `/configs` API; strict validation at read time.
- **Pure module** with the time passed in: 46 unit tests, including every minute of the day against
  a reference model.

## Production concerns addressed
- **Retries into known maintenance:** an account in a maintenance window is excluded from the
  auto-retry list when another usable connector remains. This does not address retry storms in
  general (no rate limits, back-off or health tracking).
- **PII in logs:** the new logs carry counts, flags, the profile ID and the config key only.

## What's broken or hacky
- **The integration compiles but has not been run.** The local build ran out of memory (diesel,
  9 GB). On GitHub Actions, `cargo check -p router --lib --locked` passed with the change (18m54s),
  so the router library compiles. That is compilation only: no router integration tests were run,
  no runnable router was started, and the payment demo (`scripts/maintenance-window-demo.sh`) has
  not been executed.
- The unit tests run in a harness that compiles the module outside the router; there is no
  `decide_connector`-level test.
- **Mandate validation can move (F1):** on token-based MIT, demotion changes which mandate is
  validated first, which can fail with `MandateValidationFailed` before any attempt. Documented, not
  fixed, because the fix belongs in mandate routing.
- **Per-payment parsing (F2):** only the raw config is cached; an invalid config logs an error on
  every payment. Not load-tested.

## Skipped deliberately
Time zones and days of week, write-time validation, a dedicated API or UI, metrics, the v2 API, and
paths that bypass the hook (pre-determined, pre-routing, sessions, external-3DS retry expansion).

## With another 4 hours
1. Build and start a router from this branch, run `scripts/maintenance-window-demo.sh` end to end,
   and run the router's existing tests.
2. Add a `decide_connector`-level test with a mocked config store.
3. Cache the parsed config and validate configs on write.
4. Fix F1: skip demotion, or validate across mandate entries, for token-based MIT.
5. Expose the decision in a routing-trace response field.

## Process note
`IMPLEMENTATION_PLAN.md` records the design decisions and subsequent revisions. It was updated
during implementation to include validation results and known limitations.
