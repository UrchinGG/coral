use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Period {
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

impl Period {
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "daily" => Some(Self::Daily),
            "weekly" => Some(Self::Weekly),
            "monthly" => Some(Self::Monthly),
            "yearly" => Some(Self::Yearly),
            _ => None,
        }
    }

    pub fn key(&self) -> &'static str {
        match self {
            Self::Daily => "daily",
            Self::Weekly => "weekly",
            Self::Monthly => "monthly",
            Self::Yearly => "yearly",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Daily => "Daily",
            Self::Weekly => "Weekly",
            Self::Monthly => "Monthly",
            Self::Yearly => "Yearly",
        }
    }

    pub fn dropdown_label(&self, now: DateTime<Utc>) -> String {
        let reset = self.last_reset(now);
        let eastern = (reset - Duration::hours(5)).date_naive();
        match self {
            Self::Daily => format!("Today ({})", eastern.format("%b %-d")),
            Self::Weekly => "Weekly (Since Sunday)".to_string(),
            Self::Monthly => format!("Monthly ({})", eastern.format("%B")),
            Self::Yearly => format!("Yearly ({})", eastern.year()),
        }
    }

    pub fn duration(&self) -> Duration {
        match self {
            Self::Daily => Duration::hours(24),
            Self::Weekly => Duration::days(7),
            Self::Monthly => Duration::days(30),
            Self::Yearly => Duration::days(365),
        }
    }

    pub fn fixed_preset(&self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Daily => Some(("past_24h", "Past 24 Hours")),
            Self::Weekly => Some(("past_7d", "Past 7 Days")),
            Self::Monthly => Some(("past_30d", "Past 30 Days")),
            Self::Yearly => None,
        }
    }

    pub fn last_reset(&self, now: DateTime<Utc>) -> DateTime<Utc> {
        let eastern_date = (now - Duration::hours(5)).date_naive();

        let candidate = match self {
            Self::Daily => eastern_date,
            Self::Weekly => {
                let dow = eastern_date.weekday().num_days_from_sunday();
                eastern_date - Duration::days(dow as i64)
            }
            Self::Monthly => {
                NaiveDate::from_ymd_opt(eastern_date.year(), eastern_date.month(), 1).unwrap()
            }
            Self::Yearly => NaiveDate::from_ymd_opt(eastern_date.year(), 1, 1).unwrap(),
        };

        let reset = reset_utc(candidate);
        if now >= reset {
            return reset;
        }

        let prev = match self {
            Self::Daily => candidate - Duration::days(1),
            Self::Weekly => candidate - Duration::days(7),
            Self::Monthly => {
                if candidate.month() == 1 {
                    NaiveDate::from_ymd_opt(candidate.year() - 1, 12, 1).unwrap()
                } else {
                    NaiveDate::from_ymd_opt(candidate.year(), candidate.month() - 1, 1).unwrap()
                }
            }
            Self::Yearly => NaiveDate::from_ymd_opt(candidate.year() - 1, 1, 1).unwrap(),
        };
        reset_utc(prev)
    }
}

pub fn to_eastern(at: DateTime<Utc>) -> chrono::NaiveDateTime {
    let (spring, fall) = dst_dates(at.year());
    let dst_start = spring.and_hms_opt(7, 0, 0).unwrap().and_utc();
    let dst_end = fall.and_hms_opt(6, 0, 0).unwrap().and_utc();
    let offset = if at >= dst_start && at < dst_end {
        4
    } else {
        5
    };
    (at - Duration::hours(offset)).naive_utc()
}

pub fn yearly_reset(year: i32) -> DateTime<Utc> {
    reset_utc(NaiveDate::from_ymd_opt(year, 1, 1).unwrap())
}

fn reset_utc(date: NaiveDate) -> DateTime<Utc> {
    let utc_hour = if is_eastern_dst(date) { 13 } else { 14 };
    DateTime::from_naive_utc_and_offset(date.and_hms_opt(utc_hour, 30, 0).unwrap(), Utc)
}

fn is_eastern_dst(date: NaiveDate) -> bool {
    let (spring, fall) = dst_dates(date.year());
    date >= spring && date < fall
}

fn dst_dates(year: i32) -> (NaiveDate, NaiveDate) {
    let march_1 = NaiveDate::from_ymd_opt(year, 3, 1).unwrap();
    let dow = march_1.weekday().num_days_from_sunday();
    let spring = NaiveDate::from_ymd_opt(year, 3, 1 + (7 - dow) % 7 + 7).unwrap();

    let nov_1 = NaiveDate::from_ymd_opt(year, 11, 1).unwrap();
    let dow = nov_1.weekday().num_days_from_sunday();
    let fall = NaiveDate::from_ymd_opt(year, 11, 1 + (7 - dow) % 7).unwrap();

    (spring, fall)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_eastern_follows_daylight_saving() {
        let eastern = |s: &str| to_eastern(s.parse::<DateTime<Utc>>().unwrap()).to_string();
        assert_eq!(eastern("2026-01-15T12:00:00Z"), "2026-01-15 07:00:00");
        assert_eq!(eastern("2026-07-15T12:00:00Z"), "2026-07-15 08:00:00");
        assert_eq!(eastern("2026-03-08T06:59:00Z"), "2026-03-08 01:59:00");
        assert_eq!(eastern("2026-03-08T07:00:00Z"), "2026-03-08 03:00:00");
        assert_eq!(eastern("2026-11-01T05:59:00Z"), "2026-11-01 01:59:00");
        assert_eq!(eastern("2026-11-01T06:00:00Z"), "2026-11-01 01:00:00");
    }

    #[test]
    fn yearly_reset_is_jan_first_0930_eastern() {
        assert_eq!(
            yearly_reset(2026),
            "2026-01-01T14:30:00Z".parse::<DateTime<Utc>>().unwrap()
        );
        assert_eq!(
            yearly_reset(2027),
            "2027-01-01T14:30:00Z".parse::<DateTime<Utc>>().unwrap()
        );
    }
}
