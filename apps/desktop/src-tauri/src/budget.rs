//! Spend policies are per account and UTC calendar month. Host-side enforcement is best
//! effort: never destroy a VM or interrupt an active agent to enforce a desktop limit.
use crate::{
    app::periods,
    cloud::ProviderCapabilities,
    store::{Settings, Spend},
};
use anyhow::{Result, ensure};
use chrono::{DateTime, Utc};
use std::collections::HashMap;

impl Settings {
    pub fn validate(&self, caps: &ProviderCapabilities) -> Result<()> {
        ensure!((1..=1440).contains(&self.idle_minutes), "Idle time must be between 1 minute and 24 hours.");
        for amount in self.machine_limits.values().chain(self.monthly_limit.iter()).chain(self.hourly_rate.iter()) {
            ensure!(amount.is_finite() && (0.000001..=1_000_000.0).contains(amount), "Enter a positive dollar amount.");
        }
        if self.limited() && !caps.billing_and_cost {
            ensure!(self.hourly_rate.is_some(), "Set an hourly rate so the app can estimate spend for this provider.");
        }
        if caps.native_spend_limit {
            ensure!(self.machine_limits.values().all(|d| *d >= 0.01), "Sprites limits start at $0.01.");
        }
        Ok(())
    }

    pub fn limited(&self) -> bool {
        self.monthly_limit.is_some() || !self.machine_limits.is_empty()
    }

    pub fn budget_warning(
        &self,
        spend: &HashMap<String, Spend>,
        id: Option<&str>,
        now: DateTime<Utc>,
    ) -> Option<&'static str> {
        if !self.limited() {
            return None;
        }
        let (_, month) = periods(now);
        let (mut total, mut machine) = (0., 0.);
        for row in spend.values().filter(|r| r.day >= month) {
            total += row.month;
            if Some(row.machine.as_str()) == id {
                machine += row.month;
            }
        }
        if self.monthly_limit.is_some_and(|cap| total >= cap) {
            return Some("Monthly account limit reached");
        }
        if id.and_then(|id| self.machine_limits.get(id)).is_some_and(|cap| machine >= *cap) {
            return Some("Monthly machine limit reached");
        }
        None
    }
}

/// An estimate counts only observed running time. A gap in observations (sleeping laptop,
/// app restart) is unknown, not evidence that a machine ran the entire time.
pub fn accrue(row: &mut Spend, rate: f64, seconds: i64, now: DateTime<Utc>) {
    let (day, month) = periods(now);
    if row.day < month {
        row.month = 0.0;
    }
    if row.day < day {
        row.today = 0.0;
        row.awake_secs_today = 0;
    }
    let runtime = seconds.clamp(0, 120);
    let today = runtime.min(now.timestamp() - day);
    row.day = day;
    row.at = now.timestamp();
    row.awake_secs_today += today as u64;
    row.today += rate * today as f64 / 3600.0;
    row.month += rate * runtime.min(now.timestamp() - month) as f64 / 3600.0;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::ProviderId;

    #[test]
    fn account_counts_deleted_rows_and_rolls_over_while_machine_limits_are_independent() {
        let now = DateTime::parse_from_rfc3339("2026-12-31T23:59:00Z").unwrap().to_utc();
        let settings =
            Settings { monthly_limit: Some(3.0), machine_limits: HashMap::from([("a".into(), 1.0)]), ..Default::default() };
        let mut rows = HashMap::new();
        let row = Spend {
            machine: "a".into(),
            at: now.timestamp(),
            day: periods(now).0,
            month: 1.0,
            today: 0.0,
            awake_secs_today: 0,
        };
        rows.insert("a".into(), row.clone());
        assert!(settings.budget_warning(&rows, Some("a"), now).is_some());
        assert!(settings.budget_warning(&rows, Some("b"), now).is_none());
        rows.insert("gone".into(), Spend { machine: "gone".into(), month: 2., ..row });
        assert!(settings.budget_warning(&rows, None, now).is_some());
        assert!(settings.budget_warning(&rows, Some("a"), now + chrono::TimeDelta::minutes(1)).is_none());
        assert!(settings.validate(ProviderId::Agent37.capabilities()).is_ok());
        assert!(settings.validate(ProviderId::E2b.capabilities()).is_err());
    }

    #[test]
    fn estimates_do_not_charge_an_unobserved_night_or_another_month() {
        let now = DateTime::parse_from_rfc3339("2027-01-01T00:00:30Z").unwrap().to_utc();
        let mut row = Spend { machine: "a".into(), at: 1, day: 1, month: 9., today: 1., awake_secs_today: 100 };
        accrue(&mut row, 3.60, 86400, now);
        assert_eq!(row.awake_secs_today, 30);
        assert!((row.month - 0.03).abs() < 1e-8);
        assert_eq!(row.today, row.month);
    }
}
