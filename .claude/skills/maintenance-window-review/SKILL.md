---
name: maintenance-window-review
description: Review and validate the connector maintenance-window routing change in Hyperswitch (daily UTC windows per merchant connector account that demote, then exclude, connectors in the v1 decide_connector). Use when reviewing or changing routing/maintenance_window.rs, its tests, or the step 0/1/2 integration in crates/router/src/core/payments.rs, when re-running its validation, or when asked what has and has not been verified for this feature.
---

# Connector maintenance-window review

A merchant can declare daily UTC windows, per merchant connector account (MCA), during which that
account should not receive traffic. During a window, the first attempt goes to an account outside
maintenance when one exists, and accounts in maintenance are dropped from the auto-retry list.

## Files

| File | Role |
|---|---|
| `crates/router/src/core/payments/routing/maintenance_window.rs` | Pure logic: parsing, window evaluation, demotion, exclusion. No I/O, no clock reads. |
| `crates/router/src/core/payments/routing/tests/maintenance_window.rs` | 46 unit tests for the pure module. |
| `crates/router/src/core/payments.rs` | Integration in v1 `decide_connector` (steps 0-2) and `load_maintenance_window_config`. |
| `crates/router/src/core/payments/routing.rs`, `routing/tests.rs` | Module declarations (`#[cfg(feature = "v1")]`). |
| `IMPLEMENTATION_PLAN.md` | Approved design (sections 4-5), limitations and risks (section 8), mandate analysis (section 9). |

Locate the integration by its anchor comments; line numbers drift:

```bash
grep -n "Connector maintenance windows, step 0\|// Step 1: stable demotion\|// Step 2: after mandate filtering\|async fn load_maintenance_window_config" crates/router/src/core/payments.rs
```

## Design

- **Config:** `configs` table, key `connector_maintenance_windows_{profile_id}`:
  `{"windows":[{"merchant_connector_id":"<mca id>","start_utc":"HH:MM","end_utc":"HH:MM"}]}`
  - Strict two-digit `HH:MM`, 00:00-23:59.
  - Windows are half-open `[start, end)`. `start > end` crosses midnight. `start == end` is rejected.
  - Unknown fields are rejected at both levels.
  - One invalid window rejects the whole config.
- **Step 0:** `maintenance_ids` is the set of accounts with an active window, from one UTC clock read
  (`common_utils::date_time::now()`). The set is empty when:
  - the payment is skipped: straight-through routing, or any `ProcessorPaymentToken`;
  - the config is missing, invalid or unreadable. This fails open: an invalid or unreadable config
    logs an error; a missing one logs nothing.
- **Step 1:** before `plan_payment_execution_after_routing`, a stable partition moves accounts in
  maintenance behind the rest. `order_changed` is used for logging only.
- **Step 2:** after planning, and only for `ConnectorCallType::Retryable` with a non-empty
  `maintenance_ids`, entries in maintenance are removed. If the first entry is itself in maintenance,
  the list is returned unchanged. This one guard covers both the all-in-maintenance fallback and the
  mandate reference planned against the first entry.
- `PreDetermined` and `SessionMultiple` are never changed by step 2.

## Edge cases a review must cover

- **All connectors in maintenance:** original order kept, nothing excluded, and the payment is still
  attempted (on an account in maintenance). The log shows `first_entry_in_maintenance=true`.
- **Account in maintenance already last:** `order_changed=false`, but step 2 still excludes it. This is
  why step 2 is gated on `maintenance_ids`, never on `order_changed`.
- **Entry without `merchant_connector_id`:** never matches, so it is never moved and never removed.
- **Two accounts of the same processor:** only the account in maintenance moves.
- **A maintenance account not in this payment's list:** no effect on routing. It is counted by
  `maintenance_account_count` but not by `routed_in_maintenance_count`.
- **Clock boundaries:** a window ending at 00:00, a window crossing midnight, and seconds (ignored).
- **Token-based mandate (MIT) path:** see limitation F1 below.

## Known limitations (documented, deliberately not fixed)

- **F1:** demotion changes which connector's mandate is validated first on the token-based MIT path.
  If that connector's mandate fails the status or currency check, the payment fails with
  `MandateValidationFailed` before any attempt. See IMPLEMENTATION_PLAN.md section 8 for the EUR/USD
  scenario. Fixing it would mean changing mandate routing, which is out of scope.
- **F2:** only the raw config string is cached, so it is parsed on every routed payment. An invalid
  config logs one error per payment. Not performance-tested.
- Windows are UTC only and daily only. A window is evaluated once per routing decision, not
  re-checked between retries.
- The effect on retries is only visible when auto-retries are enabled, which they are not by default.

## Workflow

1. Read IMPLEMENTATION_PLAN.md sections 5, 8 and 9 for the approved design and its limits.
2. Review with [review-checklist.md](review-checklist.md).
3. Validate with [validation.md](validation.md). Report each check as **passed** (with the command
   and log), **failed** (with the output), or **not run**.
4. Report against the status table below. Never move an item from unverified to verified without a
   run that proves it, and update the table in the same change.

## Verification status (2026-12-12)

| Check | Status |
|---|---|
| 46 unit tests of the pure module, in the isolated harness | **Passed** (after the latest log change) |
| Clippy `-D warnings` on the harness (module + tests, workspace lints) | **Passed** (module and tests unchanged since) |
| `cargo +nightly fmt --all --check` and per-file nightly rustfmt | **Passed** (after the latest log change) |
| The `payments.rs` integration compiles | **NOT VERIFIED.** Never compiled |
| `cargo check -p router --lib` locally | **Failed:** diesel ran out of memory at a 9 GB container cap |
| `cargo test -p router --lib maintenance_window` | **NOT RUN** |
| CI Clippy (`just clippy`, `just clippy fred`) | **NOT RUN** |
| MSRV 1.94.1 build | **NOT RUN** (the harness used 1.100.1) |
| `.github/workflows/tmp-router-check.yml` (hosted-runner router check) | **Created, never run** |
| End-to-end demo (real payment through the router) | **NOT RUN** |

Harness results cover only `maintenance_window.rs` and its tests. They say nothing about whether
`payments.rs` compiles or behaves correctly.

## Rules for this environment

- Do not start a local full-router build or check. It runs out of memory on this machine, and the
  user has stopped these runs. Ask first.
- Do not change WSL memory settings, delete Docker volumes, start Docker Compose, commit, push or
  trigger workflows without explicit approval.
- Do not change mandate routing, config caching or the pure routing algorithm as part of a review fix.
