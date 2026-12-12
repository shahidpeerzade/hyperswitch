# Implementation Plan: Connector Maintenance-Window Routing

> Status: **implementation and validation record.** This document started as a design plan; the revision notes below record the design corrections. It has since been updated to describe what was implemented and how it was validated. **The integration in `payments.rs` has not been verified by compilation.**
> State as of 2026-12-12: nothing on the branch is committed yet.
> Branch: `feature/custom-routing`, on top of commit `2f1fc8a5c`. Unless stated otherwise, line numbers refer to that commit (before this change), so re-check them after rebasing. Section 10 gives the locations in the changed `payments.rs`.
> Items marked **VERIFY** have not been confirmed against the source or at runtime.

### Implementation and validation status

| Item | Status |
|---|---|
| Pure module `maintenance_window.rs` and its unit tests (Step 1a) | Implemented |
| Integration into v1 `decide_connector` in `payments.rs` (Step 1b) | Implemented, **not compiled** |
| Config loader | Implemented as the private function `load_maintenance_window_config` in `payments.rs`, not in the module |
| Skip check | `should_apply_maintenance_windows` skips straight-through routing and **every** `ProcessorPaymentToken` payment, with or without an account ID |
| Isolated harness: the real module and test files, compiled outside the router | **46 passed, 0 failed** (rerun after the review's logging change) |
| Clippy on the harness, `--all-targets -- -D warnings` | **Passed**. Covers the module and its tests only, not `payments.rs` |
| CI's formatting check, `cargo +nightly fmt --all --check` | **Passed**, 0 files with differences (rerun after the review's logging change) |
| Local router compilation, `cargo check -p router --lib` | **Failed before reaching `router`**: building `diesel` exceeded the container's 9 GB memory limit |
| Hosted router check, `.github/workflows/tmp-router-check.yml` (`cargo check -p router --lib --locked -j 1` on a GitHub-hosted runner, triggered by a push to `feature/custom-routing`) | **Not run.** The workflow file exists but has not been committed, pushed or run |
| CI Clippy (`just clippy`, `just clippy fred`), `cargo test -p router`, manual demo | **Not run** |

What this means:

- The pure logic is tested.
- The code added to `payments.rs` has not been through the compiler, Clippy or a runtime test. It may contain type or borrow errors that only a router build would reveal.
- The next step is the hosted router check. It runs only after the branch, including the workflow file, is committed and pushed.
- Section 7 has the details.

## 1. Goal

Merchants often know in advance when a payment processor will be unavailable, for example "Stripe account X has maintenance every night from 01:00 to 03:00 UTC". Hyperswitch currently has no way to express this:

- The routing rule language (euclid) has no time-of-day input (`crates/euclid/src/frontend/dir.rs`).
- There is no connector downtime or health mechanism. `crates/router/src/core/health_check.rs` checks only the application's own dependencies.
- Failover today is reactive. The first attempt fails, a GSM rule (the gateway status mapping table) says `Retry`, and the next connector in the list is tried. That wastes one failed attempt on a connector known to be down.

This feature lets a merchant configure **maintenance windows per connector account (MCA)**. It applies only to payments that reach the routing hook in the v1 `decide_connector` and are not skipped there (section 2). For those payments, an account in an active window is not used, neither for the first attempt nor for automatic retries, **as long as at least one usable connector outside maintenance remains**. If every usable connector is in maintenance, the original order is kept as a fallback. So the feature does not turn a payment into a routing error just because every connector is in maintenance.

Windows are **not** enforced unconditionally:

- **Skipped at the hook:** straight-through routing and every processor-payment-token payment.
- **Never reach the hook:**
  - pre-determined connectors (sync, capture, cancel, fixed mandate);
  - pre-routing (for example Apple Pay);
  - session flows;
  - the external-3DS retry expansion;
  - the routing-input build failure path;
  - the v2 API.

These payments are routed exactly as before.

This is **not** a guarantee that it can never cause a routing error. On the token-based mandate path, demotion changes which connector's mandate is validated first. That validation can fail before any attempt is made (section 8, "Mandate validation moves to the demoted-to-first connector").

> **Revision 2.** Revision 1 only moved maintenance connectors to the back of the list, which kept them as auto-retry targets. It was changed after review, because a retry to a connector known to be in maintenance is an avoidable failed attempt. See section 5 for why the exclusion must run *after* the mandate expansion rather than at the routing step.

## 2. Routing flow and the hook point

Verified v1 flow (`crates/router/src/core/payments.rs`):

1. `payments_operation_core` calls `choose_connector` (`payments.rs:970`). That function loads the profile's fallback list and builds the routing rule input.
   - If building that input fails, it returns `Retryable(fallback)` directly and **does not call** `decide_connector` (`payments.rs:12209`).
2. `perform_routing_for_connector_selection` (`payments.rs:12449`) calls `decide_connector` (`12505`). Afterwards it writes `routed_through` and `merchant_connector_id` to the payment attempt (`12528-12530`).
3. Inside `decide_connector` (`payments.rs:12735`, `#[cfg(feature = "v1")]`):
   - **Pre-determined connector** (sync, capture, cancel, fixed mandate) or **pre-routing** (for example Apple Pay): returns early (`12758-12802`).
   - **Straight-through routing**: the request `routing` field, or the algorithm already stored on the attempt (`12828-12873`). `has_straight_through_routing` is set at `12855`.
   - **Otherwise**: `static_dynamic_routing_v1_for_payments` (`12893-12922`). This covers Single, Priority, VolumeSplit, Advanced and the optional Decision Engine hybrid stage.
   - **On failure**: the profile fallback list (`12924-12925`).
   - **Eligibility filtering**: produces `final_connectors: Vec<RoutableConnectorChoice>` (`12927-12973`). `perform_eligibility_analysis_with_fallback` (`payments/routing.rs:2761`) keeps the eligible routed connectors and then appends the eligible fallback connectors without duplicates (`2843`).
   - `core_routing::log_connectors("eligibility", &final_connectors)` (`12975`).
   - **NEW STEP 1 (demote)** goes between line 12975 and line 12977. *Implemented, together with step 0.*
   - Each choice is converted to `api::ConnectorData` (`12977-12990`).
   - `plan_payment_execution_after_routing` (`12994`, defined at `13010`) picks the execution path:
     - **Normal path:** it takes `connectors.first()` as `routed_through` and returns `ConnectorCallType::Retryable(list)` (`13117-13129`).
     - **Token-based mandate path:** `route_token_based_mandate_payment` (`13137`) expands each connector into the mandate methods it can actually use (`get_all_action_types`, `13158-13186`). Connectors with no usable method disappear. It then takes `.first()` (`13188`) and **stores that connector's mandate reference on `payment_data`** (`13193-13218`). If nothing is left, it returns `IncorrectPaymentMethodConfiguration` (`13190`).
     - **Processor-payment-token mandate path:** returns `PreDetermined(first)` (`13070`).
   - **NEW STEP 2 (exclude)** runs on the value returned by `plan_payment_execution_after_routing`, before `decide_connector` returns it (`13005`). *Implemented.*
4. At execution, the `Retryable` list becomes an iterator (`payments.rs:1390`). Auto-retries take the next connectors from it (`retry::do_gsm_actions`, called at `payments.rs:1530`).

Code after step 1 keeps the list order:

- The normal path uses `.first()` for the first attempt and the remaining items for retries.
- The token-based mandate path iterates the list with `join_all` and then `flatten`, which keeps order.
- The processor-payment-token mandate path takes `connectors.first()` (`13070`).
- Debit routing (`payments.rs:1030`) rebuilds the list by iterating it in order (`crates/router/src/core/debit_routing.rs:616`). If its result is empty, it returns the original call type unchanged (`debit_routing.rs:101-110`).

### How the automatic retry mechanism behaves (verified, `crates/router/src/core/payments/retry.rs`)

- **When retries run at all:**
  - Only for `ConnectorCallType::Retryable` (`payments.rs:1390`), after the first attempt fails.
  - Only when `config_should_call_gsm` is true (`retry.rs:974`). That means the merchant-level `should_call_gsm` setting is on **or** `profile.is_auto_retries_enabled` is true. Both default to **off**: `is_auto_retries_enabled` becomes `unwrap_or_default()` at `core/admin.rs:3780`.
  - Only when the response is a failure (`retry.rs:1001`).
- **What happens on each failure:** the loop (`retry.rs:147-265`) looks up the GSM rule for the failed connector's error.
  - `DoDefault` stops the loop.
  - `Retry` continues, but stops when the retry budget is used up ("retries exhausted", `retry.rs:164`) or the remaining list is empty ("connectors exhausted", `retry.rs:170`).
  - Otherwise it takes the **next item from the same iterator** (`get_connector_data`, `payments.rs:2967`) and tries again.
- **Same-connector retries:** 3DS step-up retries (`retry.rs:86-140`) and clear-PAN retries (`retry.rs:216-218`) reuse the **original** connector, not the list.
- **Consequence:** whatever is in the `Retryable` list at the end of `decide_connector` is exactly what auto-retry can reach. Removing a connector from that list is enough to keep retries away from it. No change to `retry.rs` is needed.

### Effect on each routing path

| Path | Reaches the hook? | Behaviour |
|---|---|---|
| Priority / Single | Yes | Accounts in maintenance are demoted, then excluded if an alternative remains |
| VolumeSplit | Yes | The sampled connector is used unless it is in maintenance |
| Advanced (euclid rules) / Decision Engine hybrid | Yes | Their output goes through the same two steps |
| Fallback connectors (appended by eligibility) | Yes | Same two steps |
| Token-based mandate (MIT) | Yes | Step 2 runs **after** the mandate expansion, so "is there an alternative?" only counts connectors that can actually serve this mandate |
| Processor-payment-token MIT **with** `merchant_connector_id` | Normally no (pre-determined early return); skipped if it does reach the hook | Unchanged. The token's account becomes the mandate connector (`payments/helpers.rs:577-610`) and is returned as `PreDetermined` by `try_get_mandate_connector` (`payments/routing.rs:1191-1225`). The implemented skip check covers every `ProcessorPaymentToken`, so this case is skipped too if some path reaches the hook. |
| Processor-payment-token MIT **without** `merchant_connector_id` | Yes, but **skipped** | Unchanged. The token belongs to one processor, but this branch sends it to `connectors.first()` (`payments.rs:13070`). Demotion could send the token to a processor that doesn't recognise it, so both steps are skipped when `recurring_details` is `ProcessorPaymentToken`. |
| Straight-through (request `routing` or stored on the attempt) | Yes, but **skipped** | Unchanged: `has_straight_through_routing == true` means the merchant chose explicitly |
| Pre-determined (sync, capture, cancel, fixed mandate) | No (early return) | Unchanged. A capture must never switch processor. |
| Pre-routing (e.g. Apple Pay) | No (early return) | Unchanged |
| Session flows (`SessionMultiple`) | No (separate path) | Unchanged |
| Rule-input build failure (`payments.rs:12209`) | No | Unchanged (known limitation) |
| External-3DS continuation retry expansion (`payments/routing.rs:1270-1361`) | No (pre-determined early return) | Unchanged; its `Retryable` list may include maintenance connectors (known limitation) |
| v2 API | No (separate `decide_connector`) | Unchanged |

## 3. Files

All five files were changed as listed. Nothing is committed.

| Action | File | Change made |
|---|---|---|
| Create | `crates/router/src/core/payments/routing/maintenance_window.rs` | 249 lines, pure functions only (no I/O, no clock): config types, parsing and validation, window evaluation, the skip check, demotion, exclusion, config key helper |
| Create | `crates/router/src/core/payments/routing/tests/maintenance_window.rs` | 670 lines, 46 unit tests |
| Modify | `crates/router/src/core/payments/routing.rs` | +2 lines: `#[cfg(feature = "v1")] pub mod maintenance_window;` |
| Modify | `crates/router/src/core/payments/routing/tests.rs` | +1 line: `mod maintenance_window;` |
| Modify | `crates/router/src/core/payments.rs` | +118 / −3 lines, v1 only. Steps 0 and 1 go after `log_connectors("eligibility")`. Step 2 wraps the result of `plan_payment_execution_after_routing`. The new private function `load_maintenance_window_config` comes directly after v1 `decide_connector`. |

**Changed from the plan:**

- The async config loader is a **private function in `payments.rs`** (`#[cfg(feature = "v1")] async fn load_maintenance_window_config`), not a public `load_maintenance_config` in the module.
  - This keeps `maintenance_window.rs` free of storage and `SessionState`.
  - That is also what lets the module and its tests compile in the isolated harness without diesel (section 7).
- `payments.rs` grew by about 118 lines, not the planned 25, because of:
  - the loader;
  - the logging, including the per-payment maintenance count and the first-entry flag added after review;
  - comments;
  - rustfmt line wrapping.

The v2 `decide_connector` is untouched.

Module layout follows existing conventions:

- The test module is declared with `#[cfg(all(test, feature = "v1"))] mod tests;` at `payments/routing.rs:2-3`.
- The workspace enables the `mod_module_files` lint, which means `foo.rs` plus a `foo/` directory, never `mod.rs`.

No database migration, no new API endpoint, no new infrastructure and no new dependencies.

## 4. Configuration

### Storage

The feature reuses the generic `configs` table (key → string), through the existing `/configs/` API.

- **Key:** `connector_maintenance_windows_{profile_id}`.
  - It is per profile because the routing algorithm, fallback list and connector accounts are all profile-scoped.
  - The key naming follows existing helpers such as `get_default_config_key` (`core/routing/helpers.rs:645`) and `get_step_up_enabled_key` (`common_utils/src/id_type/merchant.rs:94`).
- **Read:** `find_config_by_key_optional` (`crates/storage_impl/src/configs.rs:107`) checks the in-memory cache, then Redis, then the database. A missing key is also cached, so profiles without a config pay almost nothing:
  - a database "not found" becomes `Ok(None)`, and that `Option` goes through the same cache;
  - the comment at `configs.rs:139-141` says that the database's presence or absence of a key goes through the cache via `find_config_by_key_optional`.
- **Write and cache invalidation:**
  - insert: `redact_from_redis_and_publish` (`configs.rs:73`);
  - update: `publish_and_redact` (`configs.rs:91`);
  - delete: `redact_from_redis_and_publish`.
- **Precedent:** the step-up retry config is read the same way, as a JSON list that is parsed on read, with errors logged and treated as "off" (`crates/router/src/core/payments/retry.rs:274-286`).

### API usage (existing endpoints, `crates/router/src/routes/app.rs:2421`)

All calls use the admin API key, sent as `Authorization: admin-api-key=<key>` (`AdminApiAuth`, which delegates to `V2AdminApiAuth`: `crates/router/src/services/authentication.rs:1757`, reading the `Authorization` header at `2261-2264`). In dev the key is `test_admin` (`config/development.toml:190`, `config/docker_compose.toml:119`). The `/configs` routes also accept an internal API key in the `x-internal-api-key` header (`InternalApiKeyAuth`, `authentication.rs:2792`).

| Operation | Request | Notes |
|---|---|---|
| Create | `POST /configs/` with body `{"key": "...", "value": "..."}` | Returns `DuplicateConfig` if the key already exists (`core/configs.rs`, `set_config`) |
| Update | `POST /configs/{key}` with body `{"value": "..."}` | `key` is ignored in the body (`#[serde(skip_deserializing)]`, `types/api/configs.rs:8`) and taken from the path |
| Read | `GET /configs/{key}` | |
| Delete | `DELETE /configs/{key}` | |

- `value` is a **string**, so the JSON below must be escaped inside it.
- **VERIFY:** whether the create route needs the trailing slash (`web::resource("/")` under scope `/configs`).

### Format

```json
{
  "windows": [
    { "merchant_connector_id": "mca_abc123", "start_utc": "01:00", "end_utc": "03:00" },
    { "merchant_connector_id": "mca_def456", "start_utc": "22:00", "end_utc": "02:00" }
  ]
}
```

### Validation rules

Validation happens at read time, because `/configs/` stores any string without checking it.

1. The top-level object has exactly one field, `windows`, which is an array. Unknown fields are rejected (`serde(deny_unknown_fields)`) at both levels.
2. `merchant_connector_id` must deserialize as `common_utils::id_type::MerchantConnectorAccountId`.
   - That type trims the value, then requires 1-64 characters from `[A-Za-z0-9_-]`.
   - Unit tests confirm that `""`, `"   "`, `"mca a"`, `"mca!a"`, `"mca.a"` and a 65-character ID are rejected.
3. `start_utc` and `end_utc` must be strict 24-hour `HH:MM` strings: two-digit hour `00`-`23`, two-digit minute `00`-`59`.
4. `start_utc == end_utc` is rejected, because it is unclear whether it means "never" or "always".
5. `"windows": []` is valid and means no effect.
6. **If any rule fails, the whole config is rejected.** It is not partially applied.
7. A rejected config or a database read error is logged at `error` level with the config key (which contains the profile ID), and the payment is routed as if no config existed. This follows the routing module's own principle, from a comment in `perform_static_routing_v1`: "A routing failure must never fail the payment".

## 5. How windows affect connector ordering

### Window semantics

- **Time zone:** UTC only.
- **Interval:** half-open `[start, end)`. `start` is inside the window and `end` is outside.
- **Precision:** minutes. The current time is converted to the minute of the day (`hour * 60 + minute`); seconds are ignored.
- **Same-day window** (`start < end`): active when `start <= now < end`.
- **Window crossing midnight** (`start > end`): active when `now >= start` **or** `now < end`.
- **Overlaps:** several or overlapping windows for the same account are allowed. The account is in maintenance if any one of them is active.

### Two steps: demote, then exclude

**Step 0, compute `maintenance_ids`** (once, from the config and a single clock read):

- `maintenance_ids` = the set of **every** `merchant_connector_id` that has at least one window active at `now`.
- It depends only on the config and the time, **not on the connector list and not on whether anything moved**.
- Both steps use this one set. It is the only thing that decides whether step 2 runs.

> **Revision 3.** Earlier text described a "demoted set" and a test that "the demoted IDs returned match the accounts that moved". With that meaning, the order `[B, A]` with A in maintenance moves nothing, so the set would be empty and step 2 would wrongly be skipped, leaving A reachable by auto-retry. Membership in maintenance and "the order changed" are now separate outputs.

**Step 1, demote** (on `final_connectors: Vec<RoutableConnectorChoice>`, before `plan_payment_execution_after_routing`). This is a **stable partition** by membership in `maintenance_ids`:

1. Connectors **not** in maintenance first, in their original relative order.
2. Then connectors **in** maintenance, in their original relative order.

It returns the reordered list and an `order_changed: bool`, **used only for logging**. If every connector is in maintenance, or the maintenance connectors are already at the end (for example `[B, A]`), the output equals the input and `order_changed` is `false`.

**Step 2, exclude** (on the `ConnectorCallType` returned by `plan_payment_execution_after_routing`):

- Runs whenever `maintenance_ids` is non-empty, **regardless of whether step 1 moved anything**.
- Applies only to `ConnectorCallType::Retryable(list)`. `PreDetermined` and `SessionMultiple` are returned unchanged.
- Entries whose `connector_data.merchant_connector_id` is in `maintenance_ids` are removed, **only if both** of these hold:
  - at least one entry **not** in maintenance remains;
  - the **first** entry is not in maintenance.
- Otherwise the list is returned unchanged. That covers "every usable connector is in maintenance" and the defensive case where the first entry is a maintenance connector.

**Why step 2 must run after `plan_payment_execution_after_routing`, not at step 1:**

- **The mandate path filters connectors later.** For token-based mandate payments, `route_token_based_mandate_payment` drops every connector that can't serve the stored mandate (`payments.rs:13158-13186`).
- **Excluding too early can break a payable payment.** Take routed list `[B, A]` with A in maintenance, where only A holds the customer's connector mandate:
  - Excluding A at step 1 leaves `[B]`.
  - The mandate expansion then leaves `[]`.
  - The payment fails with `IncorrectPaymentMethodConfiguration` (`13190`): a misleading configuration error instead of a payment attempt.
- **After the expansion, the list holds only connectors that can actually serve this payment.** So "every usable connector is in maintenance" can be judged correctly. Here the list is `[A]`, nothing is excluded, and A is tried.

**Why step 1 (demote) is still needed:**

- `plan_payment_execution_after_routing` decides the first attempt from `.first()`:
  - normal path: `routed_through` (`13123-13127`);
  - token-based mandate path: the mandate reference stored on `payment_data` (`13193-13218`);
  - processor-payment-token path: `PreDetermined` (`13070`).
- Demoting first means that `.first()` is outside maintenance whenever any usable connector outside maintenance exists.
- Every later step keeps order, so step 2 **never removes the first entry**. `routed_through` and the stored mandate reference stay consistent with the connector actually called.
- The "first entry is not in maintenance" guard in step 2 enforces this invariant instead of assuming it.

What follows from the two steps, for payments that reach the hook and are not skipped (section 1):

- **The first attempt and every automatic retry skip maintenance connectors** whenever a usable alternative exists. Other payments are routed as before.
- **If every usable connector is in maintenance, the payment goes ahead in the original order** rather than failing with a routing error.
  - **Exception (token-based mandate path):** demotion can put a connector first whose stored mandate then fails validation, which stops the payment before any attempt. See section 8.
- **Matching is by `merchant_connector_id` only.** Two accounts of the same processor are treated independently. A mandate payment expanded into several entries for one account (one per mandate method) is excluded as a whole.
- **A choice whose `merchant_connector_id` is `None` never matches.**
  - After eligibility filtering every choice has an ID, because `filter_connector_choices` skips choices without one (`payments/routing.rs:2481`).
  - Fallback entries are created with an ID (`core/admin.rs:1787`).
  - So `None` can only happen on paths that bypass eligibility.
- **An unknown account ID in the config never matches** and has no effect.

### Integration in `decide_connector`

As implemented (not compiled; see the status table at the top). After `log_connectors("eligibility")`:

1. **Skip check.** `routing::maintenance_window::should_apply_maintenance_windows(has_straight_through_routing, payment_data.get_recurring_details())` returns `false`, which leaves `maintenance_ids` empty, when either:
   - `has_straight_through_routing` is true; or
   - `recurring_details` is `Some(RecurringDetails::ProcessorPaymentToken(_))`, **with or without** a `merchant_connector_id`.
     - It uses the same getter that `plan_payment_execution_after_routing` already uses at `payments.rs:13033`.
     - Section 9 explains why.
2. **Load the config** with the private `load_maintenance_window_config(&state, business_profile.get_id())`.
   - It calls `state.store.find_config_by_key_optional(&key)` and parses the value with `parse_maintenance_config`.
   - It returns `None`, so routing continues unchanged, when the key is absent, the config is invalid, or the read fails. The last two cases are logged at `error` level.
3. **Read the clock once.** Only when a config was loaded, call `common_utils::date_time::now().time()` once. Both steps use this single reading, so a window boundary can't fall between them.
   - `date_time::now()` (`crates/common_utils/src/lib.rs:93`) is the clock seam the project uses for replay.
   - Raw clock reads such as `time::OffsetDateTime::now_utc` are disallowed by `.clippy.toml` (`disallowed-methods`), because a clock read outside the seam cannot be reproduced on replay.
4. **Step 0:** compute `maintenance_ids` with `active_maintenance_ids(&config, now)`.
5. **Step 1:** if `maintenance_ids` isn't empty, `demote_maintenance_connectors(final_connectors, &maintenance_ids)` reorders the list. Its `order_changed` flag is used for logging only.
6. **Logging after step 1.** Log at `info` level "connector maintenance windows active", with:
   - `profile_id`;
   - `maintenance_account_count`: the number of accounts in the profile config with an active window, including accounts that are not in this payment's list. The set itself is deliberately not logged, only its size.
   - `routed_in_maintenance_count`: the number of entries in **this payment's** `final_connectors` that are in maintenance. It is counted before demotion with `is_account_in_maintenance`. `0` means this payment's list is not affected.
   - `order_changed`.

   If `order_changed` is true, it also calls `core_routing::log_connectors("maintenance_window", &reordered)`.

Around `plan_payment_execution_after_routing`:

7. The returned `ConnectorCallType` is bound to a variable, not returned directly. The call's arguments are unchanged.
8. **Step 2:** when the value is `Retryable` **and** `maintenance_ids` isn't empty, it applies `exclude_when_alternative_exists`.
   - The predicate is `is_account_in_maintenance(entry.connector_data.merchant_connector_id.as_ref(), &maintenance_ids)`.
   - `order_changed` is **not** consulted.
   - Log at `info` level "connector maintenance windows: retry list checked". Its fields are:
     - `profile_id`;
     - `first_entry_in_maintenance`, read before filtering;
     - `excluded_count`;
     - `remaining_count`.
   - How to read the fields together:
     - `first_entry_in_maintenance = true` means the list was kept whole and this payment goes to a connector in maintenance (the all-in-maintenance fallback).
     - `excluded_count = 0` with `first_entry_in_maintenance = false` means no retry entry was in maintenance.
   - The message says "checked", not "filtered", because entries are not necessarily removed.
   - The predicate is the same closure for the flag and for the exclusion. Routing and retry behaviour are unchanged by these log fields.
9. The result is returned in the same `(ConnectorCallType, false)` shape as before.

`routing_approach` and `set_routing_approach_in_attempt` are unchanged. Adding a variant is out of scope; **VERIFY** first how `RoutingApproach` is stored if this is ever wanted.

### Functions in `maintenance_window.rs`

All the functions are public and pure. Types: `MaintenanceConfigError` (`InvalidJson`, `InvalidTime`, `EmptyWindow`), `MaintenanceWindowConfig` and `MaintenanceWindow`. Private input structs use `deny_unknown_fields`.

| Function | Input → output |
|---|---|
| `should_apply_maintenance_windows` | `has_straight_through_routing: bool` + `Option<&RecurringDetails>` → `bool`. Returns `false` for straight-through routing and for every `ProcessorPaymentToken`. |
| `maintenance_windows_config_key` | profile ID → key string |
| `parse_maintenance_config` | raw config string → validated config, or an error |
| `parse_hh_mm` | `"HH:MM"` → minute of the day (`u16`, 0-1439), or an error |
| `minute_of_day` | `time::Time` → minute of the day (seconds ignored) |
| `is_window_active` | window + minute of the day → bool |
| `active_maintenance_ids` | config + `time::Time` → `HashSet<MerchantConnectorAccountId>` of **every** account with at least one active window. It doesn't look at the connector list. |
| `is_account_in_maintenance` | `Option<&MerchantConnectorAccountId>` + `&maintenance_ids` → bool. `None` never matches. |
| `demote_maintenance_connectors` | `Vec<RoutableConnectorChoice>` + `&maintenance_ids` → (reordered list, `order_changed: bool`). The flag is for logging only. |
| `exclude_when_alternative_exists` | `Vec<T>` + a predicate "is this item in maintenance" → (filtered or unchanged list, number excluded). It is generic so it can be tested with plain values; the caller passes a closure built on `is_account_in_maintenance`. |

The config loader lives outside the module. It is `load_maintenance_window_config` in `payments.rs`: private, `#[cfg(feature = "v1")]`, async. It takes `&SessionState` and `&ProfileId` and returns `Option<MaintenanceWindowConfig>`; errors are logged and mapped to `None`.

Relevant types (verified):

- `api_models::routing::RoutableConnectorChoice` (`crates/api_models/src/routing.rs:472`) has:
  - `choice_kind` (`#[serde(skip)]`);
  - `connector: RoutableConnectors` (`crates/euclid/src/enums.rs:193`);
  - `merchant_connector_id: Option<MerchantConnectorAccountId>`.
- Equality compares only `connector` and `merchant_connector_id` (`routing.rs:514`).

## 6. Unit tests

Location: `crates/router/src/core/payments/routing/tests/maintenance_window.rs`. Style follows `tests/preferred_connectors.rs`, which builds `RoutableConnectorChoice` values with `MerchantConnectorAccountId::wrap`.

**Status:** all the cases below are implemented, **46 tests** in total. All 46 pass in the isolated harness (section 7). Beyond the original plan, the file adds:

- `window_ending_at_midnight`, for a window such as 22:00-00:00;
- `every_minute_of_the_day_matches_the_reference_model`, which compares `is_window_active` and `active_maintenance_ids` with an independent reference model, for each of eight windows, at all 1,440 minutes, at seconds 0 and 59;
- `exclusion_on_connector_choices_with_and_without_account_ids`, which runs the exclusion on real `RoutableConnectorChoice` values, including entries whose `merchant_connector_id` is `None`;
- four skip-check tests (see "Skip check" below).

- Tests need no database, Redis or clock: times are passed in, built with `time::macros::time!` (the router dev-dependency has the `macros` feature, `crates/router/Cargo.toml:366`).
- `clippy.toml` allows `unwrap`, `expect` and `panic` in tests.

### Parsing and validation

- A valid config with several windows parses.
- `{"windows": []}` parses and has no effect.
- Malformed JSON is rejected.
- A missing `start_utc`, `end_utc` or `merchant_connector_id` is rejected.
- An unknown field, at the top level or in a window, is rejected.
- Bad times are rejected: `"25:00"`, `"24:00"`, `"03:60"`, `"3:00"`, `"3pm"`, `""`, `"01:00:00"`, `"+1:00"`, `"1a:00"`.
- Valid times parse to the minute of the day: `"00:00"` → 0, `"01:30"` → 90, `"23:59"` → 1439 (`hh_mm_parses_to_minute_of_day`).
- `start_utc == end_utc` is rejected.
- One invalid window among valid ones rejects the whole config.
- An invalid `merchant_connector_id` is rejected: `""`, `"   "`, `"mca a"`, `"mca!a"`, `"mca.a"` and a 65-character ID.

### Config key (`maintenance_windows_config_key`)

- The key is scoped to the profile: profile `pro_abc` gives `connector_maintenance_windows_pro_abc` (`config_key_is_scoped_to_the_profile`).

### Skip check (`should_apply_maintenance_windows`)

- Ordinary routing, with no recurring details, `MandateId` or `PaymentMethodId`: applies.
- Straight-through routing, with or without recurring details: skipped.
- `ProcessorPaymentToken` **without** `merchant_connector_id`: skipped.
- `ProcessorPaymentToken` **with** `merchant_connector_id`: skipped.

### Window evaluation

- **Normal window 01:00-03:00:**
  - 00:59 is inactive.
  - **01:00 is active (start boundary).**
  - 02:59 is active.
  - **03:00 is inactive (end boundary).**
- **Midnight crossover 22:00-02:00:**
  - 21:59 is inactive.
  - 22:00 is active.
  - 23:59 is active.
  - 00:00 is active.
  - 01:59 is active.
  - 02:00 is inactive.
- **Seconds are ignored:** 02:59:59 inside 01:00-03:00 is active.

### Maintenance set (`active_maintenance_ids`)

- No windows gives an empty set.
- Windows exist but none is active: empty set.
- One active window gives exactly that account.
- Overlapping or duplicate active windows for one account give that account once.
- An active and an inactive window for different accounts: only the active one is in the set.
- **Accounts are included whatever their position in any connector list.** The function never receives a list, so this holds by construction. The combined step 1 + step 2 tests below also check it, together with demotion and exclusion, on the pure functions only.

### Demotion (`demote_maintenance_connectors`)

- An empty connector list returns an empty list, with `order_changed = false`.
- An empty `maintenance_ids` returns the list unchanged, with `order_changed = false`.
- The first connector in maintenance moves to the end, the rest keep their order, and `order_changed = true`.
- Several connectors in maintenance keep their relative order at the end (stability).
- **All connectors in maintenance:** the original order, with `order_changed = false`.
- **Maintenance connector already last (`[B, A]`, A in maintenance):** order unchanged, with `order_changed = false`.
- **Two accounts of the same processor:** only the account in `maintenance_ids` moves.
- A choice with `merchant_connector_id: None` never moves.
- An ID in `maintenance_ids` that isn't in the list has no effect.

### Step 1 + step 2 together (pure, without `decide_connector`)

These three tests catch the revision-3 bug:

- `maintenance_connector_already_last_is_still_excluded`;
- `maintenance_connector_first_is_demoted_then_excluded`;
- `only_connector_in_maintenance_is_kept_as_fallback`.

A test helper chains `active_maintenance_ids`, then `demote_maintenance_connectors`, then `exclude_when_alternative_exists`, with the predicate built from `maintenance_ids`.

They test the **pure functions together, not `decide_connector`**:

- The helper applies the exclusion directly to the demoted `RoutableConnectorChoice` list. The real step 2 runs on the `ConnectorRoutingData` list returned by `plan_payment_execution_after_routing`, after the mandate expansion.
- The integration in `payments.rs` is not unit-tested (see "Not unit-tested" below).

- **`[B, A]`, A in maintenance:** demotion gives `order_changed = false`, `maintenance_ids = {A}`, and the final list is `[B]`. A must not remain.
- **`[A, B]`, A in maintenance:** demotion gives `[B, A]` with `order_changed = true`, and the final list is `[B]`.
- **`[A]` only, A in maintenance:** the final list is `[A]` (safety fallback).

### Exclusion (`exclude_when_alternative_exists`, tested with plain values)

- **Maintenance entry after an available one:** `[B, A]` with A in maintenance gives `[B]`. After B fails there is nothing left to retry.
- Several entries in maintenance at the end are all removed. Entries outside maintenance keep their order.
- **All entries in maintenance:** unchanged.
- **Empty list:** unchanged and empty.
- **No entry in maintenance:** unchanged, with zero excluded.
- **First entry in maintenance but a later one isn't** (the invariant is broken): unchanged. This is the defensive guard.
- **Mandate-expanded list** `[A-mandate, A-nti]` that is all in maintenance: unchanged, so step 2 does not turn this MIT payment into an error. (Section 8 covers a different case, where demotion changes which mandate is validated.)
- **Several entries for the same account** (mandate methods), with that account in maintenance and an alternative present: all of them are removed.
- The reported count of excluded entries is correct.

### Not unit-tested (would be checked by the manual demo, which has not been run)

- `load_maintenance_window_config` in `payments.rs`, which needs storage.
- The `decide_connector` integration: both steps, the mandate path and the retry interaction all need the full payment flow.
- The skip-check tests cover the decision function only, not its call site in `decide_connector`.

## 7. Build, test and demo commands

- **Rust version:** all validation ran in the `rust:1.100.1` Docker image. The host's own toolchain version was not recorded. The workspace declares `package.rust-version = "1.94.1"` (minimum supported) and there is no `rust-toolchain` file.
- **VERIFY:** a newer toolchain can introduce new clippy warnings that CI does not see.

### Validation status

| Check | Result |
|---|---|
| Isolated harness: `cargo test` | **46 passed**, 0 failed, 0 ignored, 0 filtered out |
| Isolated harness: `cargo clippy --offline --locked -j 1 --all-targets -- -D warnings` | **Passed** (exit 0). Lints the module and its tests only; it does not cover `payments.rs` |
| `cargo +nightly fmt --all --check` (the CI formatting command) | **Passed** (exit 0, no differences) |
| Local `cargo check -p router --lib -j 1 --locked --offline` (Docker, 9 GB limit) | **Failed**: `diesel` exceeded the 9 GB memory limit; `router` was never reached |
| Hosted `cargo check -p router --lib --locked -j 1` (`.github/workflows/tmp-router-check.yml`, GitHub-hosted `ubuntu-24.04`) | **Not run**: the workflow file has not been committed or pushed |
| `cargo test -p router`, CI Clippy (`RUSTFLAGS="-D warnings" just clippy` and `just clippy fred`), the MSRV (1.94.1) check, the v2 check, the demo | **Not run** |

**Re-validation after the review's logging change.** The change added `routed_in_maintenance_count` and `first_entry_in_maintenance`, and renamed "retry list filtered" to "retry list checked". It touched only `payments.rs`. Afterwards:

- **Isolated harness:** `cargo test` was rerun with the same container settings: **46 passed**, 0 failed, 0 ignored, 0 filtered out. Peak memory was 0.45 GB, with no out-of-memory kill.
  - The module and its tests were unchanged by this change (same file hashes), so this rerun confirms they still pass. It does **not** exercise the new log code, which lives in `payments.rs`.
- **Formatting:** `cargo +nightly fmt --all --check` was rerun with `rustfmt 1.12.0-nightly (cb1dc3302d 2026-12-11)`: exit 0, 0 files with differences. A per-file `rustfmt +nightly --check` of all five changed Rust files also passed.
- **Not rerun:** Clippy on the harness (its input files did not change).
- **Not attempted:** a router build or check, by decision. **The new log code is not compiled either.**
- **No new unit test was added**, for two reasons:
  - The new fields are computed inline in `payments.rs` with `is_account_in_maintenance`, which is already unit-tested.
  - `payments.rs` cannot be compiled in the harness.

**Isolated harness.** The router could not be built locally (see below). To still compile and test the real code, a throwaway crate was created **outside the repository**. Its setup:

- Its `lib.rs` includes the real `routing/maintenance_window.rs` and `routing/tests/maintenance_window.rs` from the checkout through absolute `#[path]` attributes, at the same module path as in the router (`crate::core::payments::routing`). The files were not copied or changed.
- Dependencies are the workspace's own:
  - `api_models` with `v1`;
  - `common_utils`;
  - `euclid`, as a dev-dependency;
  - `serde`, `serde_json`, `thiserror` and `time`.

  No diesel feature is enabled anywhere in its dependency tree.
- It copies three things from the root `Cargo.toml`:
  - the workspace lints;
  - `[profile.dev] debug = false`;
  - the `[patch.crates-io]` entry for `hyperswitch_masking`.
- Its `Cargo.lock` was derived from the repository's. All 552 packages resolve to the same versions and sources. The repository's `Cargo.lock` was not modified.
- Run in a `rust:1.100.1` container:
  - repository mounted read-only;
  - `--network none` for the build and tests (network was used only to install the clippy component);
  - `--memory 9g`, `-j 1`, `--offline --locked`;
  - the repository's `.clippy.toml`.

What the harness does **not** cover:

- `payments.rs`, which needs the full router and therefore diesel. The harness Clippy pass lints only the module and its tests, so it does **not** verify the router integration;
- the router's own feature set;
- CI's exact Clippy toolchain. CI uses "stable from two weeks ago", which was not reproduced.

**Formatting.** CI runs `cargo +nightly fmt --all --check` with the repository's `.rustfmt.toml` (`unstable_features`, `group_imports = "StdExternalCrate"`, `imports_granularity = "Crate"`). It was run with `rustfmt 1.12.0-nightly (cb1dc3302d 2026-12-11)` on a read-only checkout: exit 0, 0 files with differences. A per-file `rustfmt +nightly --check` of all five changed Rust files also passed. CI does not pin a nightly date, so a later nightly could in principle format differently.

**Router compilation (failed, not retried).**

- Command: `cargo check -p router --lib -j 1 --locked --offline`.
- Environment: Rust 1.100.1, container limited to 9 GB (`--memory 9g --memory-swap 9g`).
- Docker Desktop on WSL2 with 10 GB memory and 2 GB swap.
- Result: `rustc` was killed (SIGKILL) while checking `diesel` 2.3.12, which the workspace builds with `128-column-tables`.
  - The container's cgroup recorded `memory.peak = 9663676416` bytes and `oom_kill 1`.
  - Cargo exited with 101 after checking 112 crates, before reaching `router`.
- Three earlier attempts at `cargo test -p router --lib maintenance_window` were also killed while compiling `diesel`: twice with a 6 GB limit and once with 9 GB.
- Further local attempts were stopped by decision. **The integration code in `payments.rs` has therefore not been verified by the compiler, by Clippy or at runtime.** The next step is the hosted router check below.

**CI.**

- **Existing workflows:**
  - No repository workflow runs `cargo test`.
  - `CI-pr` runs only for pull requests and only on self-hosted runners. It runs:
    - `cargo check --features release` on Rust 1.94.1;
    - `just clippy` and `just clippy fred`, with `RUSTFLAGS: "-D warnings"` set for the job (`CI-pr.yml:183`, `275`, `281`);
    - a v2 check.
  - A pull request inside the fork would wait for runners that are not available there.
  - No existing workflow runs on a push to `feature/custom-routing`.
- **Temporary hosted router check, `.github/workflows/tmp-router-check.yml`:**
  - **Status:** the file exists in the working tree, but it has **not been committed, pushed or run**, so there is no result yet.
  - **Trigger:** a `push` to `feature/custom-routing` only. Once the file is committed, pushing the branch to the fork starts it.
  - **Runner:** a GitHub-hosted `ubuntu-24.04` runner, not the repository's self-hosted runner labels.
  - **Steps:**
    - prints CPU, memory and disk;
    - removes only unused SDKs (Android, .NET, Haskell) to free disk;
    - checks out the pushed commit and confirms the maintenance-window sources are present;
    - installs Rust 1.100.1 and protoc 23.x;
    - confirms with `cargo tree` that the router resolves with `v1` enabled and `v2` disabled;
    - runs `cargo check -p router --lib --locked -j 1`.
  - **What a pass would show:** the router library, including the `payments.rs` integration, type-checks with the default features on Rust 1.100.1. It would **not** run tests, Clippy, the MSRV toolchain or the demo.
  - The workflow is temporary and should be removed once it has served its purpose.

### Commands for a machine that can build the router (none of these has been run)

```shell
# Type-check the router library (the same command as .github/workflows/tmp-router-check.yml;
# the default features include v1)
cargo check -p router --lib --locked -j 1

# Run only the new unit tests (the filter matches the test module path)
cargo test -p router --lib maintenance_window

# Run all routing unit tests, to make sure nothing else broke
cargo test -p router --lib core::payments::routing

# Lint exactly as CI does. CI-pr.yml sets RUSTFLAGS="-D warnings" for the job; `just clippy`
# is a bash script that needs jq and enables all v1 features.
RUSTFLAGS="-D warnings" just clippy
RUSTFLAGS="-D warnings" just clippy fred

# Unverified local approximation, if `just` is not available (VERIFY that it matches CI closely enough):
cargo clippy -p router --all-targets -- -D warnings

# Format check, as in CI (already passed, see above)
cargo +nightly fmt --all --check
```

### Local server for the demo

`docs/try_local_system.md` describes this. The docs say the first compile "can take around 30 minutes".

```shell
docker compose --file docker-compose-development.yml up -d
# The router service runs: cargo run --bin router -- -f ./config/docker_compose.toml  (port 8080)
curl --head http://localhost:8080/health
```

`config/docker_compose.toml` has `[dummy_connector] enabled = true` and `admin_api_key = "test_admin"`.

### Demo scenario (no real payment credentials; not run)

Dummy connectors are built in, among them `fauxpay` (`crates/common_enums/src/connector_enums.rs:45`) and `stripe_test` (`connector_enums.rs:53`). They use header-key auth with any `api_key` value (`crates/router/src/core/connector_validation.rs:60`, `crates/connector_configs/toml/development.toml` `[stripe_test.connector_auth.HeaderKey]`). Card `4242424242424242` succeeds on every dummy connector (`crates/router/src/routes/dummy_connector/utils.rs:301`).

1. Create a merchant account, an API key, and two connector accounts: `fauxpay` (account A) and `stripe_test` (account B).
   - **VERIFY:** which `payment_methods_enabled` settings are needed for both accounts to pass the eligibility check for card payments.
2. Create and activate a Priority routing algorithm `[fauxpay:A, stripe_test:B]`.
3. Create a confirmed card payment. **Expected: `connector` = `fauxpay`.**
4. `POST /configs/` with key `connector_maintenance_windows_{profile_id}`, and a window on A that covers the current UTC time. Pay again. **Expected: `stripe_test`.**
5. `POST /configs/{key}` with windows on both A and B. Pay again. **Expected: `fauxpay`** (everything is in maintenance, so the original order is kept).
6. `POST /configs/{key}` with an invalid value, for example `"start_utc": "25:00"`. Pay again. **Expected: `fauxpay`**, plus an error log line.
7. `DELETE /configs/{key}`. Pay again. **Expected: `fauxpay`.** This also shows that cache invalidation works.
8. Show the maintenance log lines from the router container:
   - "connector maintenance windows active";
   - "connector maintenance windows: retry list checked";
   - the `log_connectors("maintenance_window", ...)` output;
   - for step 6, "connector maintenance window config is invalid, ignoring it".

### Optional demo: retries skip the maintenance connector

This shows step 2. Every item below is marked **VERIFY** because none of it has been run.

1. Enable auto-retries on the profile: `is_auto_retries_enabled: true`, `max_auto_retries_enabled: 1`. These are profile API fields (`crates/api_models/src/admin.rs:2615/2618`).
2. Add a GSM rule with decision `retry` for the dummy connector's decline error, using the `/gsm` API (`routes/app.rs:2822`).
   - **VERIFY** the exact code and message the dummy connector returns. `DC_08` / "Payment declined: Card declined" is a guess from `routes/dummy_connector/errors.rs:38`.
3. Activate Priority `[stripe_test:B, fauxpay:A]` and put A in a window covering the current UTC time.
4. Pay with card `4000000000000002`, which is declined on every dummy connector (`routes/dummy_connector/utils.rs:308`).
   - **Expected:** exactly one attempt (on B), and the log shows "connectors exhausted".
   - **Without the feature:** a second attempt on A.
   - **VERIFY** how to list the attempts. The payment retrieve request has an `expand_attempts` field (`crates/api_models/src/payments.rs:10435`); check which endpoint accepts it.

## 8. Known limitations and risks

### Limitations

- **UTC only.** There are no time zones and no days of the week. The `_utc` suffix on the field names is meant to prevent confusion.
- **Straight-through payments are not protected.** This is a deliberate choice to respect explicit merchant intent; removing the `has_straight_through_routing` check would change it.
  - **[V]** `has_straight_through_routing` is set when a straight-through stage is present (`payments.rs:12855` at `2f1fc8a5c`), whether or not that stage succeeds.
  - If straight-through routing fails and the profile fallback list is used instead (`12924-12925`), maintenance windows are still skipped for that payment.
- **Paths that never reach the hook are not covered:**
  - pre-determined flows;
  - pre-routing (e.g. Apple Pay);
  - the external-3DS retry expansion (`payments/routing.rs:1270-1361`);
  - session flows;
  - the rule-input build failure path (`payments.rs:12209`);
  - the v2 API.
- **Fewer chances to recover.** A connector in maintenance is not retried when an alternative exists. If the window is broader than the real outage, a payment that A could have saved now fails with B's error. This is the deliberate trade-off: a window means "do not send traffic". Merchants should keep windows tight.
- **All usable connectors in maintenance means the payment proceeds anyway**, in the original order. This is a safety fallback, not a guarantee that maintenance connectors are never called.
- **The window is evaluated once per routing decision.** A window that starts or ends during a payment's retries is not re-checked. A manual retry (a new confirm) runs routing again and re-evaluates it.
- **The difference only shows when auto-retries are enabled.** They are off by default.
- **Processor-payment-token MIT payments are not protected.** `should_apply_maintenance_windows` skips both steps for **every** `ProcessorPaymentToken`, with or without a `merchant_connector_id`, because the token is tied to one processor; see section 9.
- **Entries without a `merchant_connector_id` are never demoted or excluded.** After eligibility filtering every choice has an ID (section 5), so this only matters on paths that bypass eligibility.
- **Mandate validation moves to the demoted-to-first connector (token-based MIT only).** Demotion changes which connector is first, and on this path only the first entry's mandate is validated (section 9.2). That validation can fail before any attempt is made.
  - **Scenario:**
    - The saved payment method has connector mandates on accounts A and B. B's mandate was created in EUR, this MIT payment is in USD, and B's connector does not allow cross-currency MITs.
    - Priority is `[A, B]` and A is in maintenance.
    - **Without the feature:** A's mandate is first, passes validation, and A is attempted.
    - **With the feature:** the list becomes `[B, A]` and the expanded list starts with `B:mandate`. B's currency check fails, and the payment ends with `MandateValidationFailed` before any attempt. This happens even if B also offers a card network-transaction-ID method, because that entry comes after `B:mandate`.
  - The same failure already happens without the feature whenever the routing configuration puts B first. The feature can now cause it depending on the time of day.
  - It is not handled in code, because that would mean changing mandate routing itself, which is out of scope.
- **Logging is aggregate.** The logs carry counts and flags, not the IDs in maintenance:
  - `maintenance_account_count`;
  - `routed_in_maintenance_count`;
  - `order_changed`;
  - `first_entry_in_maintenance`;
  - `excluded_count`;
  - `remaining_count`.

  The reordered list is visible through `log_connectors("maintenance_window", ...)` only when the order changed.
- **Config parsing and its error logs happen on every routed payment.**
  - What is cached (in memory, then Redis) is the raw config string (`find_config_by_key_optional`, `crates/storage_impl/src/configs.rs:107-133`), not the parsed config. So `parse_maintenance_config` runs on every payment that passes the skip check and whose profile has a config.
  - **Invalid config:** one `error` log line per routed payment for that profile, until the config is fixed or deleted.
  - **Read error:** for example when the in-memory entry has expired and Redis is unavailable. This gives one `error` log line per routed payment, for every profile, for as long as the error lasts. Payments still route normally (fail-open).
  - **No config:** a cached lookup only, with no parsing and no log.
- **No validation when the config is written.** A bad config is only visible in logs, at payment time.
- **Admin key required.** Windows are configured with the admin API key, not a merchant key, the same as the existing step-up and retry configs.
- `routing_approach` is not changed, so analytics will not show that a reorder happened. Logs will.

### Risks

- **The integration is not compiled.** This is the main open risk. The 118 lines added to `payments.rs` have not passed `rustc`, Clippy or a runtime test. They may hide:
  - type or borrow errors, for example around `HashSet`, `id_type` or the logger macros in that file's scope;
  - unused-import or lint failures under `-D warnings`.

  Only the pure module and its tests are verified (section 7); the harness Clippy pass does not cover `payments.rs`. The hosted router check (`.github/workflows/tmp-router-check.yml`, section 7) is meant to close the compilation part of this risk. It has not been committed, pushed or run.
- **Build time and memory.** The `router` crate is large. The docs estimate about 30 minutes for the first compile and warn about memory on WSL (`docs/try_local_system.md:254`).
  - **Confirmed:** a type check of `router` could not complete locally. `diesel` alone exceeded a 9 GB container limit (section 7).
- **Toolchain drift.** Rust 1.100.1 (the Docker image used for validation, and the version in the hosted router check) is newer than the declared 1.94.1. CI's `check-msrv` job uses 1.94.1 and its Clippy job uses "stable from two weeks ago". Neither was reproduced, so lint results may differ.
- **Line numbers drift** if the branch is rebased onto a newer `main`. Re-check `decide_connector` before editing.
- **Hot-path cost and log volume (not performance-tested).** The extra work on each routed payment is:
  - one cached config lookup;
  - when a config exists: a JSON parse with account-ID validation, O(windows) window evaluation, and O(connectors) counting, demotion and exclusion.

  This is expected to be small but **has not been measured or load-tested**. Under a bad config or a cache read failure, error-log volume grows with payment traffic (see "Config parsing and its error logs" above). Caching the parsed config, or logging an invalid config less often, would reduce this. Neither is done.
- **Demo setup.** The dummy-connector eligibility setup (step 1 of the demo) is unverified and may need extra payment-method configuration.
- **Second touch point.** Step 2 wraps the return value of `plan_payment_execution_after_routing`, the function that sets `routed_through` and the mandate reference. Correctness depends on the "first entry is never removed" invariant.
  - The guard is implemented in `exclude_when_alternative_exists`.
  - It is unit-tested by `exclusion_never_removes_a_first_entry_in_maintenance`.

## 9. Verification of the two-step design

**[V]** means verified by reading the source at commit `2f1fc8a5c`. **[A]** means an assumption or inference that has not been verified.

### 9.1 What list `plan_payment_execution_after_routing` receives, and what `Retryable` contains

- **[V]** The input is `final_connectors` after eligibility filtering (and after step 1). Each entry is converted with `ConnectorData::get_connector_by_name` and then `ConnectorData` → `ConnectorRoutingData`, keeping order (`payments.rs:12977-12990`). The conversion sets `network: None` and `action_type: None` (`types/api.rs:111-119`).
- **[V]** `ConnectorCallType` has three v1 variants: `PreDetermined(ConnectorRoutingData)`, `Retryable(Vec<ConnectorRoutingData>)` and `SessionMultiple(..)` (`types/api.rs:103-109`). `decide_connector` can only produce the first two through `plan_payment_execution_after_routing`.
- **[V]** What each branch of `plan_payment_execution_after_routing` returns:

  | Branch | Condition (`payments.rs`) | Returns | Where the first connector is recorded |
  |---|---|---|---|
  | Token-based MIT | `13037-13051`, or a saved PayPal payment (`13095-13113`) | `Retryable(expanded list)` via `route_token_based_mandate_payment` | `routed_through`, `merchant_connector_id` and the **mandate reference** come from `retryable_connectors.first()` (`13188-13218`) |
  | Processor-payment-token MIT | `13063-13069` | `PreDetermined(connectors.first())` | `routed_through` (`13070-13075`) |
  | Normal | default (`13114-13129`) | `Retryable(connectors)`, the **unchanged input list** | `routed_through` = `connectors.first()` (`13117-13127`) |

- **[V]** `routed_through` and `merchant_connector_id` are written to the payment attempt after `decide_connector` returns (`payments.rs:12528-12530`).
- **[V]** Between `decide_connector` and execution, nothing else changes a `Retryable` list produced on our path:
  - `override_wallet_session_connector` (`payments.rs:6324`) returns immediately unless `wallet_session_override` is true (`6336-6338`). That needs `pre_routed == true` (`payments.rs:12195`), and only the pre-routing early return sets it (`12795`). Our path returns `(call_type, false)`.
  - Debit routing (`payments.rs:1030`) rebuilds a `Retryable` list by walking it in order (`debit_routing.rs:616-640`). If the result is empty, it returns the original call type (`debit_routing.rs:101-110`).
- **[V]** How the first attempt is chosen at execution (`payments.rs:1390-1404`): the list is cloned into an iterator, and `get_connector_data_with_routing_decision` (`payments.rs:2988-3010`) takes either:
  - `.next()`, the **first entry** (`get_connector_data`, `2967-2974`); or
  - when debit routing is active, the first entry that has a card network (`get_connector_with_networks`, `2977-2986`), from the debit-routing list.

  Auto-retry receives the **rest** of that same iterator (`payments.rs:1530`).

**Can step 2 remove the first connector or affect the first attempt?**

- **[V]** Not on the normal path. Step 1 is a stable partition, so the list is `N ++ M`: entries outside maintenance (`N`) in their original order, then entries in maintenance (`M`). The normal branch returns this list unchanged.
  - If `N` isn't empty, the first entry is in `N`. Step 2 removes only `M`, so the first entry stays, and so do `routed_through` and the first attempt.
  - If `N` is empty, step 2 doesn't run.
- **[V]** The guard "only exclude if the first entry is outside maintenance" makes this hold even if the ordering assumption is ever broken.
- **[V]** With debit routing, the debit list is built from the already filtered list, so it can't contain `M` entries when `N` exists.
- **[A]** With debit routing, the first attempt may be a later entry than `routed_through` if earlier connectors have no debit network. This is existing behaviour (`get_connector_with_networks`); this feature doesn't change it. Whether the attempt record is corrected afterwards has not been traced.

### 9.2 The mandate flow

- **[V]** `route_token_based_mandate_payment` (`payments.rs:13137-13220`):
  1. Calls `get_all_action_types` for each connector, running them concurrently with `futures::future::join_all` (imported at `payments.rs:57`). `join_all` returns results in input order, then `.flatten()` keeps that order (`13158-13186`).
  2. For each connector, `get_all_action_types` (`payments.rs:13662-13729`) returns zero or more of these methods:
     - `ConnectorMandate`, only if **this account's ID** has a stored connector mandate (`is_mandate_flow`, `13707-13711`);
     - network token with network transaction ID;
     - card with network transaction ID.

     A connector with none of them **disappears** from the list.
  3. Takes `retryable_connectors.first()`, computes its mandate reference (`get_mandate_reference_id`, `13193-13200`), stores it with `payment_data.set_mandate_id` (`13215-13218`), and returns `Retryable(retryable_connectors)`. An empty list gives `IncorrectPaymentMethodConfiguration` (`13188-13191`).
- **[V]** On retry, MIT payments recompute the mandate reference for each next connector from that entry's `action_type` (`retry.rs:196-214`). An excluded entry is never reached, so a mandate reference is never computed for it.

**Is the stored mandate connector always kept?** Let `L = N ++ M` be the list after step 1: `N` = entries whose account is not in `maintenance_ids`, `M` = entries whose account is.

- **[V]** Because `join_all` and `flatten` keep order, the expanded list is `R = expand(N) ++ expand(M)`. Every entry in `expand(N)` is outside maintenance and every entry in `expand(M)` is inside, because each expanded entry keeps its connector's `merchant_connector_id`.
- **[V] Case 1:** `expand(N)` is not empty. Then `R[0]` is in `expand(N)`, and that is the entry whose mandate reference was stored. Step 2 removes only `expand(M)`, so `R[0]` stays.
- **[V] Case 2:** `expand(N)` is empty, meaning no connector outside maintenance can serve this mandate (for example, only A holds the connector mandate). Then every entry in `R` is in maintenance, and step 2 changes nothing. A is attempted instead of the payment failing with a configuration error.
- **[V] Validation of the first entry changes with demotion.**
  - `get_mandate_reference_id` validates the connector mandate's status (`payments.rs:13267-13274`) and currency (`13276-13286`) **for the first entry only**.
  - A failure is returned with `?` as `MandateValidationFailed`. Later entries are not tried.
  - The action-type builder adds a `ConnectorMandate` entry whenever a mandate record exists for the account (`with_mandate_flow`, `13544-13555`). It does not check status or currency.
  - So when demotion changes `R[0]`, it also changes which mandate is validated. See the limitation in section 8.
- **[V] Case 3:** `R` is empty. This happens with or without the feature: step 1 removes nothing, so `expand` sees the same set of connectors.
- **[V]** So the guard is redundant under the verified ordering, but it is kept as a cheap invariant check.

**Hazard found: processor-payment-token MIT without `merchant_connector_id`.**

- **[V]** `ProcessorPaymentToken` has an optional `merchant_connector_id` (`crates/api_models/src/mandates.rs:236-241`).
  - **With** an ID: the ID becomes the mandate connector (`payments/helpers.rs:577-610`). `try_get_mandate_connector` (`payments/routing.rs:1191-1225`) then returns `PreDetermined` before our hook.
  - **Without** an ID: the branch at `payments.rs:13063-13091` sends the processor's token to `connectors.first()`. That token is specific to one processor.
- **[A]** Demotion could move a different processor to the front, which would then receive a token it doesn't recognise.
- **Decision (implemented):** skip both steps when `recurring_details` is `ProcessorPaymentToken`, with or without an account ID, so this path is unchanged.
  - The check is `should_apply_maintenance_windows` (section 5, integration step 1).
  - It is covered by two unit tests, one with an account ID and one without.

### 9.3 Control flow as implemented (pseudocode of the uncompiled `payments.rs` change)

Both steps live inside the v1 `decide_connector` (`crates/router/src/core/payments.rs`, line 12735). Line numbers in the comments refer to `2f1fc8a5c`; section 10 gives the locations after the change.

```text
decide_connector(...):
    ... existing: pre-determined / pre-routing early returns (12758-12802) ...
    ... existing: straight-through or static/dynamic routing, fallback (12828-12925) ...
    ... existing: eligibility filtering -> final_connectors (12927-12973) ...
    log_connectors("eligibility", final_connectors)                        # 12975

    # ---- STEP 0: MAINTENANCE SET  (inserted between 12975 and 12977) ----
    maintenance_ids = {}
    if should_apply_maintenance_windows(has_straight_through_routing,
                                        payment_data.get_recurring_details()):   # false for straight-through
                                                                                 # and for every ProcessorPaymentToken
        config = load_maintenance_window_config(state, profile_id)        # private fn in payments.rs; cached configs table;
                                                                          # None on absent, invalid (logged) or read error (logged)
        if config is Some:
            now = date_time::now().time()                                 # single clock read
            maintenance_ids = active_maintenance_ids(config, now)        # ALL accounts in an active window; position-independent

    # ---- STEP 1: DEMOTE ----
    if maintenance_ids not empty:
        routed_in_maintenance_count = count of final_connectors in maintenance_ids      # before demotion
        (final_connectors, order_changed) = demote_maintenance_connectors(final_connectors, maintenance_ids)
        log info "connector maintenance windows active":
            profile_id, maintenance_account_count, routed_in_maintenance_count, order_changed
        if order_changed: log_connectors("maintenance_window", final_connectors)

    connector_data = convert final_connectors to ConnectorRoutingData      # existing 12977-12990, unchanged
    set_routing_approach_in_attempt(...)                                   # existing 12992, unchanged

    # ---- existing call, now bound instead of returned directly (12994-13005) ----
    call_type = plan_payment_execution_after_routing(..., connector_data, ...)?

    # ---- STEP 2: EXCLUDE FROM RETRY LIST  (gated on maintenance_ids, never on order_changed) ----
    if call_type is Retryable(list) and maintenance_ids not empty:
        in_maintenance = |e| is_account_in_maintenance(e.connector_data.merchant_connector_id, maintenance_ids)
        first_entry_in_maintenance = list.first() satisfies in_maintenance               # before filtering
        (list, excluded_count) = exclude_when_alternative_exists(list, in_maintenance)
                                                                          # unchanged if the first entry is in maintenance,
                                                                          # which includes "all entries in maintenance"
        log info "connector maintenance windows: retry list checked":
            profile_id, first_entry_in_maintenance, excluded_count, remaining_count
        call_type = Retryable(list)
    return (call_type, false)
```

**Normal card payment.** Profile Priority `[A, B, C]`, A in maintenance, auto-retries on.

```text
eligibility           -> [A, B, C]
maintenance_ids       -> {A}
step 1 (demote)       -> [B, C, A]      order_changed = true
plan (normal branch)  -> routed_through = B; Retryable([B, C, A])
step 2 (exclude)      -> Retryable([B, C])           # first entry B kept
execution             -> first attempt B (iterator.next())
B fails, GSM = Retry  -> retry C (next item); if C fails -> "connectors exhausted", A never called
```

**Normal card payment, maintenance connector already last.** Priority `[B, A]`, A in maintenance.

```text
eligibility           -> [B, A]
maintenance_ids       -> {A}                          # position-independent
step 1 (demote)       -> [B, A]          order_changed = false   (nothing moved)
plan (normal branch)  -> routed_through = B; Retryable([B, A])
step 2 (exclude)      -> runs because maintenance_ids is non-empty -> Retryable([B])
execution             -> first attempt B; if B fails with a retryable error -> "connectors exhausted", A never called
```

**Token-based mandate (MIT) payment.** Routed `[A, B]`, A in maintenance, only A holds the connector mandate, B supports a network-transaction-ID MIT.

```text
maintenance_ids       -> {A}
step 1 (demote)       -> [B, A]          order_changed = true
plan (mandate branch) -> expand: B -> [B:nti], A -> [A:mandate]  => [B:nti, A:mandate]
                         first = B:nti -> mandate reference = NTI for B, stored on payment_data
step 2 (exclude)      -> [B:nti]                       # first entry kept, so the stored reference stays valid
execution             -> attempt B with NTI; retry list empty -> A never called
```

Same, but B has no usable MIT method:

```text
plan (mandate branch) -> expand: B -> [], A -> [A:mandate] => [A:mandate]
                         first = A:mandate -> reference stored for A
step 2 (exclude)      -> no entry outside maintenance -> unchanged [A:mandate]
execution             -> attempt A (safety fallback; same as without the feature)
```

**[A]** Each pseudocode scenario assumes that the GSM rules and profile settings allow retries, and that every connector passes eligibility filtering. The demo would check this at runtime, but it has not been run.

## 10. Where the change sits in `payments.rs` (working tree)

These line numbers are for the uncommitted working tree, not for `2f1fc8a5c`.

| Lines | Content |
|---|---|
| 12977-12994 | Step 0: the skip check, the config load and `maintenance_ids` |
| 12996-13027 | Step 1: `routed_in_maintenance_count`, demotion and its logging |
| 13046-13056 | `plan_payment_execution_after_routing`, now bound to `connector_call_type`. The arguments are unchanged. |
| 13058-13090 | Step 2: `first_entry_in_maintenance`, retry-list exclusion and its logging; then `Ok((connector_call_type, false))` |
| 13093-13121 | The private `load_maintenance_window_config` |

`git diff --numstat` for the tracked files is:

- `payments.rs`: +118 / −3;
- `routing.rs`: +2;
- `routing/tests.rs`: +1.

The two new files, `routing/maintenance_window.rs` and `routing/tests/maintenance_window.rs`, are untracked.
