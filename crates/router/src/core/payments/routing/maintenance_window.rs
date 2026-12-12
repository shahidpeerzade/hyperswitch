//! Connector maintenance windows.
//!
//! A merchant can declare daily UTC windows, per merchant connector account, during which that
//! account should not receive traffic. The config is stored in the `configs` table under
//! [`maintenance_windows_config_key`].
//!
//! Routing uses it in two steps:
//! 1. [`demote_maintenance_connectors`] moves accounts in an active window behind the others,
//!    before the execution plan picks the first connector.
//! 2. [`exclude_when_alternative_exists`] drops them from the planned retry list, but only when
//!    the first planned entry is outside maintenance.
//!
//! Both steps use one set, [`active_maintenance_ids`], which depends only on the config and the
//! time, never on the position of a connector in the list. [`should_apply_maintenance_windows`]
//! decides whether a payment takes part at all.

use std::collections::HashSet;

use api_models::{mandates::RecurringDetails, routing::RoutableConnectorChoice};
use common_utils::id_type;

const CONFIG_KEY_PREFIX: &str = "connector_maintenance_windows";
const MINUTES_PER_HOUR: u16 = 60;
const HOURS_PER_DAY: u16 = 24;

/// Reasons a maintenance window config value is rejected as a whole.
#[derive(Debug, thiserror::Error)]
pub enum MaintenanceConfigError {
    #[error("invalid maintenance window config: {0}")]
    InvalidJson(#[from] serde_json::Error),
    #[error("invalid time `{value}`: expected HH:MM between 00:00 and 23:59")]
    InvalidTime { value: String },
    #[error("maintenance window for `{merchant_connector_id}` has the same start and end time")]
    EmptyWindow { merchant_connector_id: String },
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct MaintenanceWindowConfigInput {
    windows: Vec<MaintenanceWindowInput>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct MaintenanceWindowInput {
    merchant_connector_id: id_type::MerchantConnectorAccountId,
    start_utc: String,
    end_utc: String,
}

/// A validated maintenance window config. Only [`parse_maintenance_config`] creates one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaintenanceWindowConfig {
    windows: Vec<MaintenanceWindow>,
}

impl MaintenanceWindowConfig {
    pub fn windows(&self) -> &[MaintenanceWindow] {
        &self.windows
    }
}

/// One daily UTC window, as the half-open interval `[start_minute, end_minute)`.
/// `start_minute > end_minute` means the window crosses midnight.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaintenanceWindow {
    merchant_connector_id: id_type::MerchantConnectorAccountId,
    start_minute: u16,
    end_minute: u16,
}

impl MaintenanceWindow {
    pub fn merchant_connector_id(&self) -> &id_type::MerchantConnectorAccountId {
        &self.merchant_connector_id
    }

    pub fn start_minute(&self) -> u16 {
        self.start_minute
    }

    pub fn end_minute(&self) -> u16 {
        self.end_minute
    }
}

/// Whether maintenance windows apply to the routing of this payment.
///
/// They are skipped for straight-through routing, where the connectors were chosen for this
/// payment explicitly, and for every processor payment token: the token belongs to one processor,
/// so the connector order must not change, even if the token also names an account.
pub fn should_apply_maintenance_windows(
    has_straight_through_routing: bool,
    recurring_details: Option<&RecurringDetails>,
) -> bool {
    !has_straight_through_routing
        && !matches!(
            recurring_details,
            Some(RecurringDetails::ProcessorPaymentToken(_))
        )
}

/// The `configs` table key holding the maintenance windows of a profile.
pub fn maintenance_windows_config_key(profile_id: &id_type::ProfileId) -> String {
    format!("{CONFIG_KEY_PREFIX}_{}", profile_id.get_string_repr())
}

/// Parses and validates a config value. Any invalid window rejects the whole config.
pub fn parse_maintenance_config(
    raw: &str,
) -> Result<MaintenanceWindowConfig, MaintenanceConfigError> {
    let input: MaintenanceWindowConfigInput = serde_json::from_str(raw)?;

    let windows = input
        .windows
        .into_iter()
        .map(|window| {
            let start_minute = parse_hh_mm(&window.start_utc)?;
            let end_minute = parse_hh_mm(&window.end_utc)?;
            if start_minute == end_minute {
                return Err(MaintenanceConfigError::EmptyWindow {
                    merchant_connector_id: window
                        .merchant_connector_id
                        .get_string_repr()
                        .to_owned(),
                });
            }
            Ok(MaintenanceWindow {
                merchant_connector_id: window.merchant_connector_id,
                start_minute,
                end_minute,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;

    Ok(MaintenanceWindowConfig { windows })
}

/// Parses a strict two-digit `HH:MM` 24-hour time into the minute of the day (0..=1439).
pub fn parse_hh_mm(value: &str) -> Result<u16, MaintenanceConfigError> {
    let invalid = || MaintenanceConfigError::InvalidTime {
        value: value.to_owned(),
    };
    let is_two_digits = |part: &str| part.len() == 2 && part.bytes().all(|b| b.is_ascii_digit());

    let (hours, minutes) = value.split_once(':').ok_or_else(invalid)?;
    if !is_two_digits(hours) || !is_two_digits(minutes) {
        return Err(invalid());
    }

    let hours: u16 = hours.parse().map_err(|_| invalid())?;
    let minutes: u16 = minutes.parse().map_err(|_| invalid())?;
    if hours >= HOURS_PER_DAY || minutes >= MINUTES_PER_HOUR {
        return Err(invalid());
    }

    Ok(hours * MINUTES_PER_HOUR + minutes)
}

/// The minute of the day of `time`. Seconds and smaller units are ignored.
pub fn minute_of_day(time: time::Time) -> u16 {
    u16::from(time.hour()) * MINUTES_PER_HOUR + u16::from(time.minute())
}

/// Whether `window` covers `minute_of_day`, treating the window as `[start, end)`.
pub fn is_window_active(window: &MaintenanceWindow, minute_of_day: u16) -> bool {
    if window.start_minute < window.end_minute {
        window.start_minute <= minute_of_day && minute_of_day < window.end_minute
    } else {
        minute_of_day >= window.start_minute || minute_of_day < window.end_minute
    }
}

/// Every merchant connector account that has at least one window active at `now`.
pub fn active_maintenance_ids(
    config: &MaintenanceWindowConfig,
    now: time::Time,
) -> HashSet<id_type::MerchantConnectorAccountId> {
    let minute = minute_of_day(now);
    config
        .windows
        .iter()
        .filter(|window| is_window_active(window, minute))
        .map(|window| window.merchant_connector_id.clone())
        .collect()
}

/// Whether an optional merchant connector account id is in `maintenance_ids`.
/// An entry without an id never matches.
pub fn is_account_in_maintenance(
    merchant_connector_id: Option<&id_type::MerchantConnectorAccountId>,
    maintenance_ids: &HashSet<id_type::MerchantConnectorAccountId>,
) -> bool {
    merchant_connector_id.is_some_and(|id| maintenance_ids.contains(id))
}

/// Stable partition: connectors outside maintenance first, then connectors in maintenance, each
/// group in its original order. The returned flag says whether the order changed; it is meant
/// for logging only and must not decide whether maintenance handling applies.
pub fn demote_maintenance_connectors(
    connectors: Vec<RoutableConnectorChoice>,
    maintenance_ids: &HashSet<id_type::MerchantConnectorAccountId>,
) -> (Vec<RoutableConnectorChoice>, bool) {
    let in_maintenance = |choice: &RoutableConnectorChoice| {
        is_account_in_maintenance(choice.merchant_connector_id.as_ref(), maintenance_ids)
    };

    let mut seen_maintenance = false;
    let order_changed = connectors.iter().any(|choice| {
        if in_maintenance(choice) {
            seen_maintenance = true;
            false
        } else {
            seen_maintenance
        }
    });
    if !order_changed {
        return (connectors, false);
    }

    let (mut reordered, demoted): (Vec<_>, Vec<_>) = connectors
        .into_iter()
        .partition(|choice| !in_maintenance(choice));
    reordered.extend(demoted);
    (reordered, true)
}

/// Removes entries in maintenance from a planned connector list, returning the list and the
/// number of entries removed.
///
/// The first entry is the one the first attempt, and for mandate payments the stored mandate
/// reference, was planned against, so it is never removed: if it is in maintenance the list is
/// returned unchanged. When it is outside maintenance it is itself the remaining alternative.
pub fn exclude_when_alternative_exists<T>(
    items: Vec<T>,
    is_in_maintenance: impl Fn(&T) -> bool,
) -> (Vec<T>, usize) {
    let first_is_available = items.first().is_some_and(|first| !is_in_maintenance(first));
    if !first_is_available {
        return (items, 0);
    }

    let original_len = items.len();
    let kept: Vec<T> = items
        .into_iter()
        .filter(|item| !is_in_maintenance(item))
        .collect();
    let excluded = original_len.saturating_sub(kept.len());
    (kept, excluded)
}
