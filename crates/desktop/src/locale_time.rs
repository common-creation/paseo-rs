//! Local calendar timestamps for prompts and turn completion.

use crate::i18n::Lang;
use crate::timeline::format_message_timestamp;
use rune::LocalTime;
use std::sync::atomic::{AtomicBool, Ordering};

static FIXED: AtomicBool = AtomicBool::new(cfg!(test));

/// Call before rendering headless scenes. This fixes the locale, preserving local time.
pub(crate) fn set_fixed_locale_for_tests() {
    FIXED.store(true, Ordering::Relaxed);
}

pub(crate) fn format_prompt_timestamp(millis: i64, now_millis: i64) -> String {
    #[cfg(target_os = "macos")]
    if !FIXED.load(Ordering::Relaxed) {
        return system_time(
            millis,
            template(millis, now_millis, LocalTime::at),
            now_millis,
        );
    }
    format_message_timestamp(millis, now_millis, LocalTime::at)
}

/// Upstream `formatResetTime`: the time today, with the weekday for the next six days and with
/// the date after that. Names follow the app language and the clock the system's 12/24h setting.
/// `None` once the time has passed.
pub(crate) fn format_reset_time(millis: i64, now_millis: i64, lang: Lang) -> Option<String> {
    if millis <= now_millis {
        return None;
    }
    let (at, now) = (LocalTime::at(millis), LocalTime::at(now_millis));
    let day = |ms: i64, local: &LocalTime| {
        (ms.div_euclid(1000) + i64::from(local.offset)).div_euclid(86_400)
    };
    let date = day(millis, &at);
    let time = clock(millis, now_millis, &at);
    // 1970-01-01 was a Thursday.
    let index = usize::try_from((date + 4).rem_euclid(7)).unwrap_or_default();
    let weekday = match lang {
        Lang::Ja => ["日", "月", "火", "水", "木", "金", "土"][index],
        Lang::En => ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][index],
    };
    Some(match (date - day(now_millis, &now), lang) {
        (0, _) => time,
        (..=6, _) => format!("{weekday} {time}"),
        (_, Lang::Ja) => format!("{}月{}日({weekday}) {time}", at.month, at.day),
        (_, Lang::En) => format!("{weekday}, {} {}, {time}", month_name(&at), at.day),
    })
}

fn month_name(at: &LocalTime) -> &'static str {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    MONTHS[(at.month as usize + 11) % 12]
}

/// Upstream `formatTimeAgo`: the elapsed time, and the date once a week has passed.
pub(crate) fn format_time_ago(iso: &str, now_millis: i64, lang: Lang) -> Option<String> {
    let millis = crate::sidebar_model::iso_millis(iso)?;
    if now_millis - millis < 7 * 86_400_000 {
        return crate::agent_usage::ago(iso, now_millis, lang);
    }
    let at = LocalTime::at(millis);
    Some(match lang {
        Lang::Ja => format!("{}月{}日", at.month, at.day),
        Lang::En => format!("{} {}", month_name(&at), at.day),
    })
}

/// Upstream `formatCompactTimeAgo`, which is the same in every language.
pub(crate) fn format_compact_time_ago(iso: &str, now_millis: i64) -> Option<String> {
    let millis = crate::sidebar_model::iso_millis(iso)?;
    let minutes = (now_millis - millis).div_euclid(60_000);
    Some(match minutes {
        ..1 => "now".to_owned(),
        1..60 => format!("{minutes}m"),
        60..1440 => format!("{}h", minutes / 60),
        1440..10_080 => format!("{}d", minutes / 1440),
        _ => {
            let at = LocalTime::at(millis);
            format!("{} {}", month_name(&at), at.day)
        }
    })
}

/// Upstream `formatHeartbeatRunTime`: like [`format_reset_time`], and only the time of day for a
/// run that is due.
pub(crate) fn format_run_time(millis: i64, now_millis: i64, lang: Lang) -> String {
    format_reset_time(millis, now_millis, lang)
        .unwrap_or_else(|| clock(millis, now_millis, &LocalTime::at(millis)))
}

fn clock(millis: i64, now_millis: i64, at: &LocalTime) -> String {
    #[cfg(target_os = "macos")]
    if !FIXED.load(Ordering::Relaxed) {
        return system_time(millis, "jmm", now_millis);
    }
    let _ = (millis, now_millis);
    format!("{}:{:02}", at.hour, at.minute)
}

#[cfg(any(target_os = "macos", test))]
fn template(millis: i64, now_millis: i64, local: impl Fn(i64) -> LocalTime) -> &'static str {
    // Use each instant's own offset across daylight saving changes.
    let day = |ms: i64| (ms.div_euclid(1000) + i64::from(local(ms).offset)).div_euclid(86_400);
    match day(now_millis) - day(millis) {
        0 => "jmm",
        1..=6 => "EEEEjmm",
        _ => "yMMMdjmm",
    }
}

#[cfg(target_os = "macos")]
#[derive(Default)]
struct TimeCache {
    epoch: i64,
    formatters: std::collections::HashMap<&'static str, Box<dyn Fn(i64) -> String>>,
    labels: std::collections::HashMap<(i64, &'static str), String>,
}

#[cfg(target_os = "macos")]
impl TimeCache {
    fn format(&mut self, millis: i64, pattern: &'static str, now: i64) -> String {
        use objc2_foundation::{NSDate, NSDateFormatter, NSLocale, NSString};
        // Refresh both locale and time zone preferences within five minutes.
        let epoch = now.div_euclid(300_000);
        if self.epoch != epoch {
            self.epoch = epoch;
            self.formatters.clear();
            self.labels.clear();
        }
        let key = (millis, pattern);
        if let Some(label) = self.labels.get(&key) {
            return label.clone();
        }
        let format = self.formatters.entry(pattern).or_insert_with(|| {
            let formatter = NSDateFormatter::new();
            formatter.setLocale(Some(&NSLocale::autoupdatingCurrentLocale()));
            formatter.setLocalizedDateFormatFromTemplate(&NSString::from_str(pattern));
            Box::new(move |ms| {
                let date = NSDate::dateWithTimeIntervalSince1970(ms as f64 / 1000.);
                formatter.stringFromDate(&date).to_string()
            })
        });
        let label = format(millis);
        if self.labels.len() >= 4096 {
            self.labels.clear();
        }
        self.labels.insert(key, label.clone());
        label
    }
}

#[cfg(target_os = "macos")]
fn system_time(millis: i64, pattern: &'static str, now: i64) -> String {
    thread_local! {
        static CACHE: std::cell::RefCell<TimeCache> = Default::default();
    }
    CACHE.with_borrow_mut(|cache| cache.format(millis, pattern, now))
}

pub(crate) fn iso8601_now() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let millis = now.subsec_millis();
    let seconds = now.as_secs();
    let days = seconds / 86_400;
    let time = seconds % 86_400;
    // Civil date from days since the epoch (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        time / 3_600,
        time % 3_600 / 60,
        time % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    const DAY: i64 = 86_400_000;

    #[test]
    fn fixed_matches_timeline() {
        set_fixed_locale_for_tests();
        let at = 5 * 60_000;
        for now in [at, DAY, 6 * DAY, 7 * DAY, -DAY] {
            assert_eq!(
                format_prompt_timestamp(at, now),
                format_message_timestamp(at, now, LocalTime::at)
            );
        }
    }

    #[test]
    fn reset_times_add_the_weekday_then_the_date() {
        set_fixed_locale_for_tests();
        // Local noon on Friday, 2027-01-15, whatever the zone.
        let noon = 1_800_014_400_000;
        let now = noon - i64::from(LocalTime::at(noon).offset) * 1000;
        let reset = |ms, lang| format_reset_time(ms, now, lang);
        assert_eq!(reset(now, Lang::Ja), None);
        assert_eq!(reset(now + 300_000, Lang::En).as_deref(), Some("12:05"));
        let (days, later) = (now + 3 * DAY, now + 7 * DAY);
        assert_eq!(reset(days, Lang::En).as_deref(), Some("Mon 12:00"));
        assert_eq!(reset(days, Lang::Ja).as_deref(), Some("月 12:00"));
        assert_eq!(
            reset(later, Lang::En).as_deref(),
            Some("Fri, Jan 22, 12:00")
        );
        assert_eq!(reset(later, Lang::Ja).as_deref(), Some("1月22日(金) 12:00"));
    }

    #[test]
    fn compact_ages_have_no_prose() {
        let at = "2027-01-15T12:00:00Z";
        let since = crate::sidebar_model::iso_millis(at).unwrap();
        let age = |minutes: i64| format_compact_time_ago(at, since + minutes * 60_000).unwrap();
        assert_eq!(age(0), "now");
        assert_eq!(age(59), "59m");
        assert_eq!(age(23 * 60), "23h");
        assert_eq!(age(2 * 1440), "2d");
        assert!(age(8 * 1440).starts_with("Jan 1"));
    }

    #[test]
    fn a_week_ago_becomes_a_date() {
        let noon = 1_800_014_400_000;
        let ago =
            |days: i64, lang| format_time_ago("2027-01-15T12:00:00Z", noon + days * DAY, lang);
        assert_eq!(ago(6, Lang::Ja).as_deref(), Some("6日前"));
        assert_eq!(ago(7, Lang::Ja).as_deref(), Some("1月15日"));
        assert_eq!(ago(7, Lang::En).as_deref(), Some("Jan 15"));
    }

    #[test]
    fn local_calendar_boundaries() {
        let jst = |ms| LocalTime::at_offset(ms, 9 * 3600);
        let midnight = -9 * 3_600_000;
        assert_eq!(template(midnight, midnight + DAY - 1, jst), "jmm");
        assert_eq!(template(midnight - 1, midnight, jst), "EEEEjmm");
        assert_eq!(template(midnight, midnight + 6 * DAY, jst), "EEEEjmm");
        assert_eq!(template(midnight, midnight + 7 * DAY, jst), "yMMMdjmm");
        assert_eq!(template(midnight, midnight - 1, jst), "yMMMdjmm");
        assert_eq!(
            template(-1, DAY - 3_600_000, |ms| LocalTime::at_offset(
                ms,
                if ms < 0 { 3600 } else { 0 }
            )),
            "jmm"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn cache_reuses_templates_and_expires_labels() {
        let mut cache = TimeCache::default();
        let first = cache.format(0, "jmm", 0);
        assert_eq!(cache.format(0, "jmm", 1), first);
        cache.format(1, "jmm", 2);
        assert_eq!((cache.formatters.len(), cache.labels.len()), (1, 2));
        cache.format(0, "EEEEjmm", 3);
        assert_eq!((cache.formatters.len(), cache.labels.len()), (2, 3));
        cache.format(0, "jmm", 300_000);
        assert_eq!((cache.formatters.len(), cache.labels.len()), (1, 1));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn system_clock_includes_minutes() {
        let millis = 1_800_000_000_000;
        let minute = format!("{:02}", LocalTime::at(millis).minute);
        for pattern in ["jmm", "EEEEjmm", "yMMMdjmm"] {
            let output = system_time(millis, pattern, millis);
            assert!(output.contains(&minute), "{output:?}");
        }
    }
}
