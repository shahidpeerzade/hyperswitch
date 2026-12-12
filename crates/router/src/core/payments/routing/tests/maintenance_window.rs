use std::collections::HashSet;

use api_models::{
    mandates::{ProcessorPaymentToken, RecurringDetails},
    routing::{RoutableChoiceKind, RoutableConnectorChoice},
};
use common_utils::id_type;
use euclid::enums::RoutableConnectors;
use serde_json::json;
use time::macros::time;

use crate::core::payments::routing::maintenance_window::{
    active_maintenance_ids, demote_maintenance_connectors, exclude_when_alternative_exists,
    is_account_in_maintenance, is_window_active, maintenance_windows_config_key, minute_of_day,
    parse_hh_mm, parse_maintenance_config, should_apply_maintenance_windows,
    MaintenanceConfigError, MaintenanceWindow, MaintenanceWindowConfig,
};

fn mca(id: &str) -> id_type::MerchantConnectorAccountId {
    id_type::MerchantConnectorAccountId::wrap(id.to_string()).expect("valid test account id")
}

fn choice(connector: RoutableConnectors, mca_id: &str) -> RoutableConnectorChoice {
    RoutableConnectorChoice {
        choice_kind: RoutableChoiceKind::FullStruct,
        connector,
        merchant_connector_id: Some(mca(mca_id)),
    }
}

fn ids(mca_ids: &[&str]) -> HashSet<id_type::MerchantConnectorAccountId> {
    mca_ids.iter().map(|id| mca(id)).collect()
}

fn config(value: serde_json::Value) -> MaintenanceWindowConfig {
    parse_maintenance_config(&value.to_string()).expect("valid test config")
}

fn window(mca_id: &str, start: &str, end: &str) -> serde_json::Value {
    json!({ "merchant_connector_id": mca_id, "start_utc": start, "end_utc": end })
}

fn single_window(start: &str, end: &str) -> MaintenanceWindow {
    config(json!({ "windows": [window("mca_a", start, end)] }))
        .windows()
        .first()
        .expect("one window")
        .clone()
}

fn active_at(window: &MaintenanceWindow, now: time::Time) -> bool {
    is_window_active(window, minute_of_day(now))
}

fn processor_payment_token(mca_id: Option<&str>) -> RecurringDetails {
    RecurringDetails::ProcessorPaymentToken(ProcessorPaymentToken {
        processor_payment_token: "token_123".to_string(),
        merchant_connector_id: mca_id.map(mca),
        processor_payment_token_details: None,
    })
}

// ---------- skip conditions ----------

#[test]
fn applies_to_ordinary_routing() {
    assert!(should_apply_maintenance_windows(false, None));
    let mandate_id = RecurringDetails::MandateId("man_123".to_string());
    let payment_method_id = RecurringDetails::PaymentMethodId("pm_123".to_string());
    assert!(should_apply_maintenance_windows(false, Some(&mandate_id)));
    assert!(should_apply_maintenance_windows(
        false,
        Some(&payment_method_id)
    ));
}

#[test]
fn skipped_for_straight_through_routing() {
    let payment_method_id = RecurringDetails::PaymentMethodId("pm_123".to_string());
    assert!(!should_apply_maintenance_windows(true, None));
    assert!(!should_apply_maintenance_windows(
        true,
        Some(&payment_method_id)
    ));
}

#[test]
fn skipped_for_processor_payment_token_without_account_id() {
    let token = processor_payment_token(None);
    assert!(!should_apply_maintenance_windows(false, Some(&token)));
    assert!(!should_apply_maintenance_windows(true, Some(&token)));
}

#[test]
fn skipped_for_processor_payment_token_with_account_id() {
    let token = processor_payment_token(Some("mca_a"));
    assert!(!should_apply_maintenance_windows(false, Some(&token)));
    assert!(!should_apply_maintenance_windows(true, Some(&token)));
}

// ---------- config key ----------

#[test]
fn config_key_is_scoped_to_the_profile() {
    let profile_id =
        id_type::ProfileId::try_from(std::borrow::Cow::from("pro_abc")).expect("valid profile");
    assert_eq!(
        maintenance_windows_config_key(&profile_id),
        "connector_maintenance_windows_pro_abc"
    );
}

// ---------- parsing and validation ----------

#[test]
fn valid_config_with_multiple_windows_parses() {
    let parsed = config(json!({
        "windows": [
            window("mca_a", "01:00", "03:00"),
            window("mca_b", "22:00", "02:00"),
        ]
    }));
    let windows = parsed.windows();
    assert_eq!(windows.len(), 2);

    let first = windows.first().expect("first window");
    assert_eq!(first.merchant_connector_id(), &mca("mca_a"));
    assert_eq!((first.start_minute(), first.end_minute()), (60, 180));

    let second = windows.get(1).expect("second window");
    assert_eq!(second.merchant_connector_id(), &mca("mca_b"));
    assert_eq!((second.start_minute(), second.end_minute()), (1320, 120));
}

#[test]
fn empty_window_list_is_valid_and_has_no_effect() {
    let parsed = config(json!({ "windows": [] }));
    assert!(parsed.windows().is_empty());
    assert!(active_maintenance_ids(&parsed, time!(12:00)).is_empty());
}

#[test]
fn malformed_json_is_rejected() {
    for raw in ["", "{", "not json", "{\"windows\": [}"] {
        assert!(
            matches!(
                parse_maintenance_config(raw),
                Err(MaintenanceConfigError::InvalidJson(_))
            ),
            "expected rejection for {raw:?}"
        );
    }
}

#[test]
fn missing_fields_are_rejected() {
    let cases = [
        json!({}),
        json!({ "windows": [{ "start_utc": "01:00", "end_utc": "03:00" }] }),
        json!({ "windows": [{ "merchant_connector_id": "mca_a", "end_utc": "03:00" }] }),
        json!({ "windows": [{ "merchant_connector_id": "mca_a", "start_utc": "01:00" }] }),
    ];
    for case in cases {
        assert!(
            parse_maintenance_config(&case.to_string()).is_err(),
            "expected rejection for {case}"
        );
    }
}

#[test]
fn unknown_fields_are_rejected_at_both_levels() {
    let top_level = json!({ "windows": [], "timezone": "IST" });
    let in_window = json!({
        "windows": [{
            "merchant_connector_id": "mca_a",
            "start_utc": "01:00",
            "end_utc": "03:00",
            "days": ["mon"]
        }]
    });
    for case in [top_level, in_window] {
        assert!(
            matches!(
                parse_maintenance_config(&case.to_string()),
                Err(MaintenanceConfigError::InvalidJson(_))
            ),
            "expected rejection for {case}"
        );
    }
}

#[test]
fn bad_times_are_rejected_in_start_and_end() {
    for bad in [
        "25:00", "24:00", "03:60", "3:00", "3pm", "", "01:00:00", "+1:00", "1a:00",
    ] {
        let as_start = json!({ "windows": [window("mca_a", bad, "03:00")] });
        let as_end = json!({ "windows": [window("mca_a", "01:00", bad)] });
        for case in [as_start, as_end] {
            assert!(
                matches!(
                    parse_maintenance_config(&case.to_string()),
                    Err(MaintenanceConfigError::InvalidTime { .. })
                ),
                "expected rejection for {case}"
            );
        }
    }
}

#[test]
fn hh_mm_parses_to_minute_of_day() {
    assert_eq!(parse_hh_mm("00:00").ok(), Some(0));
    assert_eq!(parse_hh_mm("01:30").ok(), Some(90));
    assert_eq!(parse_hh_mm("23:59").ok(), Some(1439));
}

#[test]
fn equal_start_and_end_is_rejected() {
    let case = json!({ "windows": [window("mca_a", "03:00", "03:00")] });
    assert!(matches!(
        parse_maintenance_config(&case.to_string()),
        Err(MaintenanceConfigError::EmptyWindow { .. })
    ));
}

#[test]
fn one_invalid_window_rejects_the_whole_config() {
    let case = json!({
        "windows": [
            window("mca_a", "01:00", "03:00"),
            window("mca_b", "25:00", "03:00"),
            window("mca_c", "22:00", "02:00"),
        ]
    });
    assert!(parse_maintenance_config(&case.to_string()).is_err());
}

#[test]
fn invalid_merchant_connector_ids_are_rejected() {
    // MerchantConnectorAccountId trims, then requires 1..=64 characters from [A-Za-z0-9_-].
    let too_long = "a".repeat(65);
    for bad in ["", "   ", "mca a", "mca!a", "mca.a", too_long.as_str()] {
        let case = json!({ "windows": [window(bad, "01:00", "03:00")] });
        assert!(
            matches!(
                parse_maintenance_config(&case.to_string()),
                Err(MaintenanceConfigError::InvalidJson(_))
            ),
            "expected rejection for {bad:?}"
        );
    }
}

// ---------- window evaluation ----------

#[test]
fn normal_window_boundaries() {
    let window = single_window("01:00", "03:00");
    assert!(!active_at(&window, time!(00:59)));
    assert!(active_at(&window, time!(01:00)), "start is inclusive");
    assert!(active_at(&window, time!(02:59)));
    assert!(!active_at(&window, time!(03:00)), "end is exclusive");
}

#[test]
fn midnight_crossover_window() {
    let window = single_window("22:00", "02:00");
    assert!(!active_at(&window, time!(21:59)));
    assert!(active_at(&window, time!(22:00)));
    assert!(active_at(&window, time!(23:59)));
    assert!(active_at(&window, time!(00:00)));
    assert!(active_at(&window, time!(01:59)));
    assert!(!active_at(&window, time!(02:00)));
}

#[test]
fn window_ending_at_midnight() {
    let window = single_window("22:00", "00:00");
    assert_eq!((window.start_minute(), window.end_minute()), (1320, 0));
    assert!(!active_at(&window, time!(21:59)));
    assert!(active_at(&window, time!(22:00)), "start is inclusive");
    assert!(active_at(&window, time!(23:59)));
    assert!(active_at(&window, time!(23:59:59)));
    assert!(
        !active_at(&window, time!(00:00)),
        "midnight is the exclusive end"
    );
    assert!(!active_at(&window, time!(00:01)));
    assert!(!active_at(&window, time!(12:00)));
}

#[test]
fn seconds_are_ignored() {
    assert_eq!(minute_of_day(time!(02:59:59)), 179);
    let parsed = config(json!({ "windows": [window("mca_a", "01:00", "03:00")] }));
    assert_eq!(
        active_maintenance_ids(&parsed, time!(02:59:59)),
        ids(&["mca_a"])
    );
}

const MINUTES_PER_DAY: u16 = 1440;

/// Reference model: walk forward one minute at a time from `start`, wrapping at midnight, until
/// `end` is reached. Every minute visited is inside the window; `end` itself is not.
fn reference_covered_minutes(start: u16, end: u16) -> HashSet<u16> {
    let mut covered = HashSet::new();
    let mut minute = start;
    while minute != end {
        covered.insert(minute);
        minute = (minute + 1) % MINUTES_PER_DAY;
    }
    covered
}

#[test]
fn every_minute_of_the_day_matches_the_reference_model() {
    let windows = [
        ("01:00", "03:00"),
        ("22:00", "02:00"),
        ("22:00", "00:00"),
        ("00:00", "02:00"),
        ("23:59", "00:00"),
        ("00:00", "23:59"),
        ("12:30", "12:31"),
        ("23:00", "22:59"),
    ];
    for (start, end) in windows {
        let parsed = config(json!({ "windows": [window("mca_a", start, end)] }));
        let parsed_window = parsed.windows().first().expect("one window").clone();
        let expected = reference_covered_minutes(
            parse_hh_mm(start).expect("valid start"),
            parse_hh_mm(end).expect("valid end"),
        );
        assert!(!expected.is_empty(), "{start}-{end} covers no minute");

        for minute in 0..MINUTES_PER_DAY {
            let hour = u8::try_from(minute / 60).expect("hour fits in u8");
            let minute_of_hour = u8::try_from(minute % 60).expect("minute fits in u8");
            let should_be_active = expected.contains(&minute);

            for second in [0, 59] {
                let now = time::Time::from_hms(hour, minute_of_hour, second).expect("valid time");
                assert_eq!(minute_of_day(now), minute);
                assert_eq!(
                    is_window_active(&parsed_window, minute_of_day(now)),
                    should_be_active,
                    "window {start}-{end} at {now}"
                );
                assert_eq!(
                    active_maintenance_ids(&parsed, now).contains(&mca("mca_a")),
                    should_be_active,
                    "maintenance set for {start}-{end} at {now}"
                );
            }
        }
    }
}

// ---------- maintenance set ----------

#[test]
fn no_windows_gives_an_empty_set() {
    let parsed = config(json!({ "windows": [] }));
    assert!(active_maintenance_ids(&parsed, time!(02:00)).is_empty());
}

#[test]
fn no_active_window_gives_an_empty_set() {
    let parsed = config(json!({
        "windows": [window("mca_a", "01:00", "03:00"), window("mca_b", "22:00", "23:00")]
    }));
    assert!(active_maintenance_ids(&parsed, time!(12:00)).is_empty());
}

#[test]
fn one_active_window_gives_exactly_that_account() {
    let parsed = config(json!({ "windows": [window("mca_a", "01:00", "03:00")] }));
    assert_eq!(
        active_maintenance_ids(&parsed, time!(02:00)),
        ids(&["mca_a"])
    );
}

#[test]
fn overlapping_windows_for_one_account_give_it_once() {
    let parsed = config(json!({
        "windows": [
            window("mca_a", "01:00", "03:00"),
            window("mca_a", "02:00", "04:00"),
            window("mca_a", "01:00", "03:00"),
        ]
    }));
    let active = active_maintenance_ids(&parsed, time!(02:30));
    assert_eq!(active.len(), 1);
    assert_eq!(active, ids(&["mca_a"]));
}

#[test]
fn only_accounts_with_an_active_window_are_included() {
    let parsed = config(json!({
        "windows": [window("mca_a", "01:00", "03:00"), window("mca_b", "05:00", "06:00")]
    }));
    assert_eq!(
        active_maintenance_ids(&parsed, time!(02:00)),
        ids(&["mca_a"])
    );
}

// ---------- demotion ----------

#[test]
fn demotion_of_empty_list() {
    let (result, order_changed) = demote_maintenance_connectors(vec![], &ids(&["mca_a"]));
    assert!(result.is_empty());
    assert!(!order_changed);
}

#[test]
fn demotion_with_empty_maintenance_set_is_a_no_op() {
    let connectors = vec![
        choice(RoutableConnectors::Stripe, "mca_a"),
        choice(RoutableConnectors::Adyen, "mca_b"),
    ];
    let (result, order_changed) = demote_maintenance_connectors(connectors.clone(), &ids(&[]));
    assert_eq!(result, connectors);
    assert!(!order_changed);
}

#[test]
fn first_connector_in_maintenance_moves_to_the_end() {
    let a = choice(RoutableConnectors::Stripe, "mca_a");
    let b = choice(RoutableConnectors::Adyen, "mca_b");
    let c = choice(RoutableConnectors::Checkout, "mca_c");
    let (result, order_changed) =
        demote_maintenance_connectors(vec![a.clone(), b.clone(), c.clone()], &ids(&["mca_a"]));
    assert_eq!(result, vec![b, c, a]);
    assert!(order_changed);
}

#[test]
fn several_maintenance_connectors_keep_their_relative_order() {
    let a = choice(RoutableConnectors::Stripe, "mca_a");
    let b = choice(RoutableConnectors::Adyen, "mca_b");
    let c = choice(RoutableConnectors::Checkout, "mca_c");
    let d = choice(RoutableConnectors::Stripe, "mca_d");
    let (result, order_changed) = demote_maintenance_connectors(
        vec![a.clone(), b.clone(), c.clone(), d.clone()],
        &ids(&["mca_a", "mca_c"]),
    );
    assert_eq!(result, vec![b, d, a, c]);
    assert!(order_changed);
}

#[test]
fn all_connectors_in_maintenance_keep_the_original_order() {
    let connectors = vec![
        choice(RoutableConnectors::Stripe, "mca_a"),
        choice(RoutableConnectors::Adyen, "mca_b"),
    ];
    let (result, order_changed) =
        demote_maintenance_connectors(connectors.clone(), &ids(&["mca_a", "mca_b"]));
    assert_eq!(result, connectors);
    assert!(!order_changed);
}

#[test]
fn maintenance_connector_already_last_is_not_moved() {
    let connectors = vec![
        choice(RoutableConnectors::Adyen, "mca_b"),
        choice(RoutableConnectors::Stripe, "mca_a"),
    ];
    let (result, order_changed) =
        demote_maintenance_connectors(connectors.clone(), &ids(&["mca_a"]));
    assert_eq!(result, connectors);
    assert!(!order_changed);
}

#[test]
fn only_the_account_in_maintenance_moves_for_the_same_processor() {
    let stripe_one = choice(RoutableConnectors::Stripe, "mca_stripe_1");
    let stripe_two = choice(RoutableConnectors::Stripe, "mca_stripe_2");
    let (result, order_changed) = demote_maintenance_connectors(
        vec![stripe_one.clone(), stripe_two.clone()],
        &ids(&["mca_stripe_1"]),
    );
    assert_eq!(result, vec![stripe_two, stripe_one]);
    assert!(order_changed);
}

#[test]
fn choice_without_account_id_never_moves() {
    let without_id = RoutableConnectorChoice {
        choice_kind: RoutableChoiceKind::OnlyConnector,
        connector: RoutableConnectors::Stripe,
        merchant_connector_id: None,
    };
    let b = choice(RoutableConnectors::Adyen, "mca_b");
    let connectors = vec![without_id, b];
    let (result, order_changed) =
        demote_maintenance_connectors(connectors.clone(), &ids(&["mca_a"]));
    assert_eq!(result, connectors);
    assert!(!order_changed);
}

#[test]
fn maintenance_id_not_in_the_list_has_no_effect() {
    let connectors = vec![
        choice(RoutableConnectors::Stripe, "mca_a"),
        choice(RoutableConnectors::Adyen, "mca_b"),
    ];
    let (result, order_changed) =
        demote_maintenance_connectors(connectors.clone(), &ids(&["mca_unknown"]));
    assert_eq!(result, connectors);
    assert!(!order_changed);
}

// ---------- step 1 + step 2 together ----------

/// Mirrors the planned integration: one maintenance set drives both steps, and step 2 is gated
/// only on that set being non-empty, never on `order_changed`.
fn route_with_maintenance(
    connectors: Vec<RoutableConnectorChoice>,
    parsed: &MaintenanceWindowConfig,
    now: time::Time,
) -> (Vec<RoutableConnectorChoice>, bool) {
    let maintenance_ids = active_maintenance_ids(parsed, now);
    let (demoted, order_changed) = demote_maintenance_connectors(connectors, &maintenance_ids);
    if maintenance_ids.is_empty() {
        return (demoted, order_changed);
    }
    let (kept, _) = exclude_when_alternative_exists(demoted, |entry| {
        is_account_in_maintenance(entry.merchant_connector_id.as_ref(), &maintenance_ids)
    });
    (kept, order_changed)
}

#[test]
fn maintenance_connector_already_last_is_still_excluded() {
    let parsed = config(json!({ "windows": [window("mca_a", "01:00", "03:00")] }));
    let a = choice(RoutableConnectors::Stripe, "mca_a");
    let b = choice(RoutableConnectors::Adyen, "mca_b");

    assert_eq!(
        active_maintenance_ids(&parsed, time!(02:00)),
        ids(&["mca_a"])
    );
    let (result, order_changed) = route_with_maintenance(vec![b.clone(), a], &parsed, time!(02:00));
    assert!(!order_changed, "nothing moved");
    assert_eq!(result, vec![b], "A must not remain as a retry target");
}

#[test]
fn maintenance_connector_first_is_demoted_then_excluded() {
    let parsed = config(json!({ "windows": [window("mca_a", "01:00", "03:00")] }));
    let a = choice(RoutableConnectors::Stripe, "mca_a");
    let b = choice(RoutableConnectors::Adyen, "mca_b");

    let (result, order_changed) = route_with_maintenance(vec![a, b.clone()], &parsed, time!(02:00));
    assert!(order_changed);
    assert_eq!(result, vec![b]);
}

#[test]
fn only_connector_in_maintenance_is_kept_as_fallback() {
    let parsed = config(json!({ "windows": [window("mca_a", "01:00", "03:00")] }));
    let a = choice(RoutableConnectors::Stripe, "mca_a");

    let (result, order_changed) = route_with_maintenance(vec![a.clone()], &parsed, time!(02:00));
    assert!(!order_changed);
    assert_eq!(result, vec![a]);
}

// ---------- exclusion with plain values ----------

#[test]
fn exclusion_removes_maintenance_entry_after_available_one() {
    let (kept, excluded) = exclude_when_alternative_exists(vec!["B", "A"], |x| *x == "A");
    assert_eq!(kept, vec!["B"]);
    assert_eq!(excluded, 1);
}

#[test]
fn exclusion_removes_all_maintenance_entries_and_keeps_order() {
    let (kept, excluded) =
        exclude_when_alternative_exists(vec!["B", "C", "A", "D"], |x| ["A", "D"].contains(x));
    assert_eq!(kept, vec!["B", "C"]);
    assert_eq!(excluded, 2);
}

#[test]
fn exclusion_keeps_list_when_all_entries_are_in_maintenance() {
    let (kept, excluded) = exclude_when_alternative_exists(vec!["A", "D"], |_| true);
    assert_eq!(kept, vec!["A", "D"]);
    assert_eq!(excluded, 0);
}

#[test]
fn exclusion_of_empty_list() {
    let (kept, excluded) = exclude_when_alternative_exists(Vec::<&str>::new(), |_| true);
    assert!(kept.is_empty());
    assert_eq!(excluded, 0);
}

#[test]
fn exclusion_with_nothing_in_maintenance() {
    let (kept, excluded) = exclude_when_alternative_exists(vec!["B", "C"], |_| false);
    assert_eq!(kept, vec!["B", "C"]);
    assert_eq!(excluded, 0);
}

#[test]
fn exclusion_never_removes_a_first_entry_in_maintenance() {
    let (kept, excluded) = exclude_when_alternative_exists(vec!["A", "B"], |x| *x == "A");
    assert_eq!(kept, vec!["A", "B"]);
    assert_eq!(excluded, 0);
}

#[test]
fn exclusion_keeps_mandate_list_that_is_all_in_maintenance() {
    let expanded = vec![("A", "mandate"), ("A", "nti")];
    let (kept, excluded) = exclude_when_alternative_exists(expanded.clone(), |(id, _)| *id == "A");
    assert_eq!(kept, expanded);
    assert_eq!(excluded, 0);
}

#[test]
fn exclusion_removes_every_entry_of_an_account_in_maintenance() {
    let expanded = vec![("B", "nti"), ("A", "mandate"), ("A", "nti")];
    let (kept, excluded) = exclude_when_alternative_exists(expanded, |(id, _)| *id == "A");
    assert_eq!(kept, vec![("B", "nti")]);
    assert_eq!(excluded, 2);
}

#[test]
fn exclusion_on_connector_choices_with_and_without_account_ids() {
    let maintenance_ids = ids(&["mca_a"]);
    let in_maintenance = |entry: &RoutableConnectorChoice| {
        is_account_in_maintenance(entry.merchant_connector_id.as_ref(), &maintenance_ids)
    };
    let a = choice(RoutableConnectors::Stripe, "mca_a");
    let b = choice(RoutableConnectors::Adyen, "mca_b");
    let without_id = RoutableConnectorChoice {
        choice_kind: RoutableChoiceKind::OnlyConnector,
        connector: RoutableConnectors::Checkout,
        merchant_connector_id: None,
    };

    // Available first entry: the entry in maintenance is dropped, the entry without an id is kept.
    let (kept, excluded) = exclude_when_alternative_exists(
        vec![b.clone(), a.clone(), without_id.clone()],
        in_maintenance,
    );
    assert_eq!(kept, vec![b.clone(), without_id.clone()]);
    assert_eq!(excluded, 1);

    // An entry without an id never matches, so as the first entry it counts as available.
    let (kept, excluded) =
        exclude_when_alternative_exists(vec![without_id.clone(), a.clone()], in_maintenance);
    assert_eq!(kept, vec![without_id.clone()]);
    assert_eq!(excluded, 1);

    // First entry in maintenance: nothing is removed and the order is unchanged.
    let original = vec![a, without_id, b];
    let (kept, excluded) = exclude_when_alternative_exists(original.clone(), in_maintenance);
    assert_eq!(kept, original);
    assert_eq!(excluded, 0);
}
