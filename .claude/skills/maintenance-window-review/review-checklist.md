# Review checklist: connector maintenance windows

Report findings as **confirmed** (file:line plus a concrete scenario) or **plausible** (needs a
check). Never report a speculative issue as a confirmed bug.

## 1. Pure module (`routing/maintenance_window.rs`)

- [ ] No I/O and no clock reads: the time is passed in (`active_maintenance_ids(config, now)`).
- [ ] Parsing: `deny_unknown_fields` on both structs; strict two-digit `HH:MM`; `start == end` is
      rejected; one bad window rejects the whole config.
- [ ] `is_window_active` is half-open and handles crossing midnight. It is checked exhaustively by
      `every_minute_of_the_day_matches_the_reference_model`.
- [ ] `demote_maintenance_connectors` is a stable partition, and `order_changed` is true only when an
      entry outside maintenance follows one in maintenance.
- [ ] `exclude_when_alternative_exists` returns the list unchanged when the first entry is in
      maintenance (`exclusion_never_removes_a_first_entry_in_maintenance`).
- [ ] No hard-coded connectors, currencies or IDs.
- [ ] Doc comments describe what the code does. Check every one against the code.

## 2. Integration (`payments.rs`, v1 `decide_connector`)

- [ ] **Step 0** is gated by `should_apply_maintenance_windows(has_straight_through_routing,
      payment_data.get_recurring_details())` and reads the clock exactly once.
- [ ] **Step 1** runs after eligibility filtering and `log_connectors("eligibility", ...)`, and before
      conversion to `ConnectorData` and `plan_payment_execution_after_routing`.
- [ ] **Step 2** matches only `ConnectorCallType::Retryable` with `!maintenance_ids.is_empty()`, and is
      never gated on `order_changed`. `other => other` leaves every other variant untouched.
- [ ] `first_entry_in_maintenance` is read before filtering.
- [ ] `load_maintenance_window_config` fails open in all three branches. The logs carry the config
      key and the error, never the config value.
- [ ] Everything new is `#[cfg(feature = "v1")]`; the v2 `decide_connector` is untouched.

## 3. Routing scenarios (expected results)

Priority `[A, B, C]`; "in maint." means the account is in `maintenance_ids`.

| Situation | After step 1 | Retry list after step 2 | Unit test |
|---|---|---|---|
| A in maint. | `[B, C, A]` | `[B, C]` | `maintenance_connector_first_is_demoted_then_excluded` |
| C in maint. (already last) | unchanged, `order_changed=false` | `[A, B]` | `maintenance_connector_already_last_is_still_excluded` |
| All in maint. | unchanged | unchanged, `first_entry_in_maintenance=true` | `all_connectors_in_maintenance_keep_the_original_order`, `exclusion_keeps_list_when_all_entries_are_in_maintenance` |
| Only `[A]`, A in maint. | `[A]` | `[A]` | `only_connector_in_maintenance_is_kept_as_fallback` |
| Straight-through routing | skipped | skipped | `skipped_for_straight_through_routing` |
| Processor payment token | skipped | skipped | `skipped_for_processor_payment_token_*` |
| Invalid or unreadable config | unchanged, error log | unchanged | parse tests only; the loader is not unit-tested |

These tests exercise the pure functions, not `decide_connector`. The integration itself has no test.

## 4. Retry behaviour

- [ ] **Execution:** `ConnectorCallType::Retryable(ref connectors)` becomes
      `connectors.clone().into_iter()`. The first entry is the first attempt; the rest are auto-retry
      candidates (`grep -n "ConnectorCallType::Retryable(ref connectors)" crates/router/src/core/payments.rs`).
      So step 2 is what keeps retries off accounts in maintenance.
- [ ] **MIT retries:** `retry.rs` (the `is_mit_payment` branch) calls `get_mandate_reference_id` again
      for each retried entry, so removing entries leaves no stale mandate reference. (Read, not tested.)
- [ ] **Debit routing:** `handle_retryable_connector` in `core/debit_routing.rs` builds its list from
      the list `decide_connector` returned (`connector_data_list.clone()`), so it cannot re-add an
      excluded account. (Read, not tested.)
- [ ] **Retry storms:** excluded accounts are not retried. In the all-in-maintenance fallback, retries
      still go to accounts in maintenance. That is accepted and documented.
- [ ] **Window timing:** the window is not re-evaluated between retries. A new confirm re-runs routing.

## 5. Mandate paths

- [ ] **Token-based MIT** (`route_token_based_mandate_payment`): each connector is expanded through
      `get_all_action_types`. `.first()` alone gets `get_mandate_reference_id`, which validates the
      status (`validate_connector_mandate_status_for_mit`) and the currency
      (`helpers::validate_connector_mandate_currency`), and sets `routed_through` /
      `merchant_connector_id`. **Invariant:** step 2 never removes the first entry, so these stay
      consistent with the list.
- [ ] **F1:** demotion changes which entry is first, so validation can fail with
      `MandateValidationFailed` before any attempt. This is documented, not fixed. Do not change
      mandate routing to fix it without approval.
- [ ] **`ProcessorPaymentToken`:** both steps are skipped, with or without an account ID.

## 6. Config, caching and logs

- [ ] **F2:** `find_config_by_key_optional` (`crates/storage_impl/src/configs.rs`) caches the raw
      config, so parsing runs on every routed payment that has a config. An invalid config, or a read
      error, gives one error log per payment. Not performance-tested.
- [ ] **Log fields:** `profile_id`, the counts (`maintenance_account_count`,
      `routed_in_maintenance_count`, `excluded_count`, `remaining_count`), the flags (`order_changed`,
      `first_entry_in_maintenance`) and the config key. No payment-method data or customer PII.
- [ ] `log_connectors("maintenance_window", ...)` runs only when the order changed.

## 7. Scope

- [ ] `git status` / `git diff --numstat` show only the three modified router files, the two new Rust
      files, and the docs and workflow files expected on this branch.
- [ ] Unchanged: euclid / the pure routing algorithm, mandate routing logic, config caching, the v2
      paths.
