use std::sync::LazyLock;

use jiff::civil::{Date, DateTime, Time, Weekday};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};
use regex::Regex;

use crate::domain::DueConfidence;
use crate::domain::promise::resolve_timezone;

/// Output from parsing English/Hinglish date and time expressions relative to a reference timestamp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedDateTime {
    pub original_text: String,
    pub date: Option<Date>,
    pub time: Option<Time>,
    pub timestamp_ms: Option<i64>,
    pub timezone: String,
    pub confidence: DueConfidence,
    pub has_explicit_time: bool,
    pub explanation: String,
}

/// Complete analysis of any date/time cue in text, preserving ambiguity or invalidity flags
/// so callers never invent dates or fall back to fake defaults.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DueAnalysis {
    pub parsed: Option<ParsedDateTime>,
    pub has_ambiguous_or_invalid_hint: bool,
    pub warning: Option<String>,
}

#[derive(Debug, Clone)]
enum DateMatchKind {
    ExactDate {
        date: Date,
        ambiguous_numeric: bool,
        reason: String,
    },
    RelativeDays {
        days: i32,
        reason: String,
    },
    WeekdayTarget {
        weekday: Weekday,
        next_prefix: bool,
        reason: String,
    },
}

#[derive(Debug, Clone)]
struct DateMatch {
    start: usize,
    end: usize,
    kind: DateMatchKind,
}

#[derive(Debug, Clone)]
struct TimeMatch {
    start: usize,
    end: usize,
    time: Time,
    confidence: DueConfidence,
    reason: String,
}

static INVALID_ISO_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(\d{4})-(\d{1,2})-(\d{1,2})\b").unwrap());
static SLASH_DATE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|\b)(?:on|by|before|till|until)?\s*(\d{1,2})[/-](\d{1,2})(?:[/-](\d{2,4}))?\b",
    )
    .unwrap()
});
static MONTH_DAY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:on|by|before)?\s*(\d{1,2})(?:st|nd|rd|th)?\s+(jan(?:uary)?|feb(?:ruary)?|mar(?:ch)?|apr(?:il)?|may|jun(?:e)?|jul(?:y)?|aug(?:ust)?|sep(?:t(?:ember)?)?|oct(?:ober)?|nov(?:ember)?|dec(?:ember)?)(?:\s*,?\s*(\d{4}))?\b")
        .unwrap()
});
static DAY_AFTER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:by\s+|on\s+)?(day\s+after\s+tomorrow|parso|parson)(?:\s+tak)?\b").unwrap()
});
static TOMORROW_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:by\s+|before\s+|till\s+)?(tomorrow|tmrw|kal)(?:\s+tak)?\b").unwrap()
});
static TODAY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:by\s+|before\s+)?(tonight|today|aaj)(?:\s+tak)?\b").unwrap()
});
static AAJKAL_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\baaj\s*kal\b").unwrap());
static PAST_OR_VAGUE_DATE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(yesterday|beeta\s+kal|last\s+(?:mon(?:day)?|tue(?:sday)?|wed(?:nesday)?|thu(?:rsday)?|fri(?:day)?|sat(?:urday)?|sun(?:day)?))\b").unwrap()
});
static NEXT_WEEK_VAGUE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:next\s+week|agle\s+hafte|soon|kabhi|sometime)\b").unwrap()
});

static WEEKDAY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:(next|this|by|on|before|till|until)\s+)?(monday|mon|tuesday|tue|tues|wednesday|wed|thursday|thu|thurs|friday|fri|saturday|sat|sunday|sun)(?:\s+(ko|tak))?\b")
        .unwrap()
});

static TIME_BAJE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:(subah|morning|shaam|evening|dopahar|afternoon|raat|night)\s+(?:ko\s+)?)?(\d{1,2})(?::(\d{2}))?\s*baje(?:\s+(subah|shaam|dopahar|raat|tak))?(?:\s+tak)?\b")
        .unwrap()
});
static TIME_12H_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:at|by|before|around|ko)?\s*(\d{1,2})(?::(\d{2}))?\s*(am|pm)\b(?:\s+tak)?")
        .unwrap()
});
static TIME_24H_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:at|by|before|around)?\s*(\d{1,2}):(\d{2})(?:\s*(?:hrs?|hours?))?(?:\s+tak)?\b",
    )
    .unwrap()
});
static INVALID_CLOCK_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:at|by)?\s*(?:2[4-9]|[3-9]\d):(\d{2})\b|\b\d{1,2}:[6-9]\d\b").unwrap()
});
static EOD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:by\s+)?(eod|end\s+of\s+(?:the\s+)?day)(?:\s+tak)?\b").unwrap()
});
static PART_OF_DAY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(tonight|morning|subah|afternoon|dopahar|evening|shaam|raat)(?:\s+tak)?\b")
        .unwrap()
});

/// Parses a due expression deterministically, resolving relative tokens strictly against `reference_timestamp_ms`.
pub fn parse_due_expression(
    text: &str,
    reference_timestamp_ms: Option<i64>,
    timezone_name: &str,
) -> Option<ParsedDateTime> {
    analyze_due_expression(text, reference_timestamp_ms, timezone_name).parsed
}

/// Analyzes due expressions and returns either a resolved date/time or explicit ambiguity/invalidity warnings.
pub fn analyze_due_expression(
    text: &str,
    reference_timestamp_ms: Option<i64>,
    timezone_name: &str,
) -> DueAnalysis {
    let canonical_tz = resolve_timezone(Some(timezone_name)).unwrap_or_else(|_| "UTC".to_owned());
    let tz = TimeZone::get(&canonical_tz).unwrap_or(TimeZone::UTC);

    let ref_zoned = reference_timestamp_ms.and_then(|ms| {
        Timestamp::from_millisecond(ms)
            .ok()
            .map(|ts| ts.to_zoned_datetime(tz.clone()))
    });
    let ref_date = ref_zoned.as_ref().map(|z| z.date());
    let ref_time = ref_zoned.as_ref().map(|z| z.time());

    if INVALID_CLOCK_RE.is_match(text) {
        return DueAnalysis {
            parsed: None,
            has_ambiguous_or_invalid_hint: true,
            warning: Some(
                "Invalid clock time expression detected; skipped automatic due time.".to_owned(),
            ),
        };
    }

    if PAST_OR_VAGUE_DATE_RE.is_match(text) {
        return DueAnalysis {
            parsed: None,
            has_ambiguous_or_invalid_hint: false,
            warning: None,
        };
    }

    let date_match = match find_date_match(text, ref_date) {
        Ok(m) => m,
        Err(invalid_msg) => {
            return DueAnalysis {
                parsed: None,
                has_ambiguous_or_invalid_hint: true,
                warning: Some(invalid_msg),
            };
        }
    };

    let time_match = find_time_match(text);

    if date_match.is_none() && time_match.is_none() {
        if NEXT_WEEK_VAGUE_RE.is_match(text) {
            return DueAnalysis {
                parsed: None,
                has_ambiguous_or_invalid_hint: true,
                warning: Some(
                    "Vague timeframe without a concrete date; mark due date manually.".to_owned(),
                ),
            };
        }
        return DueAnalysis::default();
    }

    let (resolved_date, date_ambiguous, date_reason) = match &date_match {
        Some(dm) => match &dm.kind {
            DateMatchKind::ExactDate {
                date,
                ambiguous_numeric,
                reason,
            } => (Some(*date), *ambiguous_numeric, Some(reason.clone())),
            DateMatchKind::RelativeDays { days, reason } => {
                let Some(base) = ref_date else {
                    return DueAnalysis {
                        parsed: None,
                        has_ambiguous_or_invalid_hint: true,
                        warning: Some(
                            "Relative date found without a valid message timestamp.".to_owned(),
                        ),
                    };
                };
                match base.checked_add(i64::from(*days).days()) {
                    Ok(d) => (Some(d), false, Some(reason.clone())),
                    Err(_) => {
                        return DueAnalysis {
                            parsed: None,
                            has_ambiguous_or_invalid_hint: true,
                            warning: Some("Relative date arithmetic overflowed.".to_owned()),
                        };
                    }
                }
            }
            DateMatchKind::WeekdayTarget {
                weekday,
                next_prefix,
                reason,
            } => {
                let Some(base) = ref_date else {
                    return DueAnalysis {
                        parsed: None,
                        has_ambiguous_or_invalid_hint: true,
                        warning: Some(
                            "Weekday deadline found without a valid message timestamp.".to_owned(),
                        ),
                    };
                };
                let target = resolve_upcoming_weekday(base, *weekday, *next_prefix);
                (target, false, Some(reason.clone()))
            }
        },
        None => {
            // Bare time / EOD / tonight without an explicit date word resolves against reference timestamp.
            let Some(base_date) = ref_date else {
                return DueAnalysis {
                    parsed: None,
                    has_ambiguous_or_invalid_hint: true,
                    warning: Some(
                        "Time deadline found without a reference date/timestamp.".to_owned(),
                    ),
                };
            };
            if let Some(tm) = &time_match {
                let base = if let Some(rt) = ref_time {
                    if tm.time < rt && !text.to_ascii_lowercase().contains("eod") {
                        base_date.checked_add(1.day()).unwrap_or(base_date)
                    } else {
                        base_date
                    }
                } else {
                    base_date
                };
                (
                    Some(base),
                    false,
                    Some("anchored to message reference date".to_owned()),
                )
            } else {
                (None, false, None)
            }
        }
    };

    let Some(final_date) = resolved_date else {
        return DueAnalysis {
            parsed: None,
            has_ambiguous_or_invalid_hint: true,
            warning: Some("Could not resolve due date cleanly.".to_owned()),
        };
    };

    // Important semantic rule: never silently invent a clock time when none was expressed.
    let (final_time, has_explicit_time, mut confidence, time_reason) = match &time_match {
        Some(tm) => (Some(tm.time), true, tm.confidence, Some(tm.reason.clone())),
        None => (
            None,
            false,
            DueConfidence::Inferred,
            Some("no clock time expressed (date only)".to_owned()),
        ),
    };

    if date_ambiguous {
        confidence = DueConfidence::Ambiguous;
    }

    // Store internal anchor hour 18:00 when date-only so chronological sorting stays clean,
    // while `time == None` and `has_explicit_time == false` prevent displaying a fabricated clock time.
    let anchor_time = final_time.unwrap_or_else(|| Time::constant(18, 0, 0, 0));
    let civil_dt: DateTime = final_date.to_datetime(anchor_time);
    let ts_ms = tz
        .to_ambiguous_timestamp(civil_dt)
        .compatible()
        .ok()
        .map(|ts| ts.as_millisecond());

    let span_start = match (&date_match, &time_match) {
        (Some(d), Some(t)) => d.start.min(t.start),
        (Some(d), None) => d.start,
        (None, Some(t)) => t.start,
        (None, None) => 0,
    };
    let span_end = match (&date_match, &time_match) {
        (Some(d), Some(t)) => d.end.max(t.end),
        (Some(d), None) => d.end,
        (None, Some(t)) => t.end,
        (None, None) => text.len(),
    };
    let original_text = text
        .get(span_start..span_end)
        .unwrap_or(text)
        .trim()
        .to_owned();

    let explanation = match (date_reason, time_reason) {
        (Some(dr), Some(tr)) => format!("{dr}; {tr}"),
        (Some(dr), None) => dr,
        (None, Some(tr)) => tr,
        (None, None) => "parsed date expression".to_owned(),
    };

    DueAnalysis {
        parsed: Some(ParsedDateTime {
            original_text,
            date: Some(final_date),
            time: final_time,
            timestamp_ms: ts_ms,
            timezone: canonical_tz,
            confidence,
            has_explicit_time,
            explanation,
        }),
        has_ambiguous_or_invalid_hint: date_ambiguous,
        warning: if date_ambiguous {
            Some("Numeric date could be DD/MM or MM/DD; verify in review.".to_owned())
        } else {
            None
        },
    }
}

fn find_date_match(text: &str, ref_date: Option<Date>) -> Result<Option<DateMatch>, String> {
    if let Some(cap) = INVALID_ISO_RE.captures(text)
        && let Some(full) = cap.get(0)
    {
        let y: i16 = cap[1]
            .parse()
            .map_err(|_| "Invalid year in ISO date".to_owned())?;
        let m: i8 = cap[2]
            .parse()
            .map_err(|_| "Invalid month in ISO date".to_owned())?;
        let d: i8 = cap[3]
            .parse()
            .map_err(|_| "Invalid day in ISO date".to_owned())?;
        let date =
            Date::new(y, m, d).map_err(|_| format!("Invalid calendar date '{}'", full.as_str()))?;
        return Ok(Some(DateMatch {
            start: full.start(),
            end: full.end(),
            kind: DateMatchKind::ExactDate {
                date,
                ambiguous_numeric: false,
                reason: "parsed explicit ISO date".to_owned(),
            },
        }));
    }

    if let Some(cap) = MONTH_DAY_RE.captures(text)
        && let Some(full) = cap.get(0)
    {
        let day: i8 = cap[1]
            .parse()
            .map_err(|_| "Invalid day in date".to_owned())?;
        let month =
            parse_month_name(&cap[2]).ok_or_else(|| format!("Unrecognized month '{}'", &cap[2]))?;

        let explicit_year: Option<i16> = cap
            .get(3)
            .map(|m| m.as_str().parse::<i16>())
            .transpose()
            .map_err(|_| "Invalid year".to_owned())?;

        let date = if let Some(year) = explicit_year {
            Date::new(year, month, day)
                .map_err(|_| format!("Invalid calendar date '{}'", full.as_str()))?
        } else if let Some(base) = ref_date {
            resolve_missing_year_date(base, month, day)
                .ok_or_else(|| format!("Invalid calendar date '{}'", full.as_str()))?
        } else {
            return Err("Month/day without year requires a valid message timestamp.".to_owned());
        };

        return Ok(Some(DateMatch {
            start: full.start(),
            end: full.end(),
            kind: DateMatchKind::ExactDate {
                date,
                ambiguous_numeric: false,
                reason: "parsed explicit month-day date".to_owned(),
            },
        }));
    }

    if let Some(cap) = SLASH_DATE_RE.captures(text)
        && let Some(full) = cap.get(0)
    {
        let first: i8 = cap[1].parse().map_err(|_| "Invalid day/month".to_owned())?;
        let second: i8 = cap[2].parse().map_err(|_| "Invalid day/month".to_owned())?;
        let explicit_year = match cap.get(3) {
            Some(ym) => {
                let raw: i16 = ym.as_str().parse().map_err(|_| "Invalid year".to_owned())?;
                Some(if raw < 100 { 2000 + raw } else { raw })
            }
            None => None,
        };

        // Guard against impossible months/days like 31/02 or 15/14.
        let year = match explicit_year {
            Some(y) => y,
            None => ref_date.map(|r| r.year()).ok_or_else(|| {
                "Date without year requires a valid message timestamp.".to_owned()
            })?,
        };
        let mut resolved = Date::new(year, second, first)
            .map_err(|_| format!("Invalid calendar date '{}'", full.as_str()))?;
        if explicit_year.is_none()
            && let Some(base) = ref_date
            && resolved < base
        {
            resolved = Date::new(year + 1, second, first).unwrap_or(resolved);
        }
        let ambiguous_numeric = first <= 12 && second <= 12 && first != second;
        return Ok(Some(DateMatch {
            start: full.start(),
            end: full.end(),
            kind: DateMatchKind::ExactDate {
                date: resolved,
                ambiguous_numeric,
                reason: if ambiguous_numeric {
                    "parsed numeric DD/MM date (ambiguous against MM/DD)".to_owned()
                } else {
                    "parsed DD/MM numeric date".to_owned()
                },
            },
        }));
    }

    if let Some(cap) = DAY_AFTER_RE.captures(text)
        && let Some(full) = cap.get(0)
    {
        return Ok(Some(DateMatch {
            start: full.start(),
            end: full.end(),
            kind: DateMatchKind::RelativeDays {
                days: 2,
                reason: format!("resolved '{}' (+2 days)", cap[1].trim()),
            },
        }));
    }

    if !AAJKAL_RE.is_match(text)
        && let Some(cap) = TOMORROW_RE.captures(text)
        && let Some(full) = cap.get(0)
    {
        return Ok(Some(DateMatch {
            start: full.start(),
            end: full.end(),
            kind: DateMatchKind::RelativeDays {
                days: 1,
                reason: format!("resolved '{}' (+1 day)", cap[1].trim()),
            },
        }));
    }

    if !AAJKAL_RE.is_match(text)
        && let Some(cap) = TODAY_RE.captures(text)
        && let Some(full) = cap.get(0)
    {
        return Ok(Some(DateMatch {
            start: full.start(),
            end: full.end(),
            kind: DateMatchKind::RelativeDays {
                days: 0,
                reason: format!("resolved '{}' (same day)", cap[1].trim()),
            },
        }));
    }

    if let Some(cap) = WEEKDAY_RE.captures(text)
        && let Some(full) = cap.get(0)
    {
        let prefix = cap.get(1).map(|m| m.as_str().to_ascii_lowercase());
        let suffix = cap.get(3).map(|m| m.as_str().to_ascii_lowercase());
        let weekday =
            parse_weekday(&cap[2]).ok_or_else(|| format!("Unrecognized weekday '{}'", &cap[2]))?;

        // Accept weekdays cleanly when accompanied by a temporal cue (`by`, `next`, `on`, `ko`, `tak`)
        // or standalone followed closely by time expressions.
        let has_cue = prefix.is_some()
            || suffix.is_some()
            || TIME_12H_RE.is_match(&text[full.end()..])
            || TIME_24H_RE.is_match(&text[full.end()..])
            || TIME_BAJE_RE.is_match(&text[full.end()..])
            || PART_OF_DAY_RE.is_match(&text[full.end()..]);

        if has_cue {
            let is_next = prefix.as_deref() == Some("next");
            return Ok(Some(DateMatch {
                start: full.start(),
                end: full.end(),
                kind: DateMatchKind::WeekdayTarget {
                    weekday,
                    next_prefix: is_next,
                    reason: format!("resolved weekday deadline '{}'", full.as_str().trim()),
                },
            }));
        }
    }

    Ok(None)
}

fn find_time_match(text: &str) -> Option<TimeMatch> {
    if let Some(cap) = TIME_BAJE_RE.captures(text)
        && let Some(full) = cap.get(0)
    {
        let prefix = cap.get(1).map(|m| m.as_str().to_ascii_lowercase());
        let raw_hour: i8 = cap[2].parse().ok()?;
        let minute: i8 = cap
            .get(3)
            .and_then(|m| m.as_str().parse().ok())
            .unwrap_or(0);
        let suffix = cap.get(4).map(|m| m.as_str().to_ascii_lowercase());

        if !(1..=23).contains(&raw_hour) || !(0..=59).contains(&minute) {
            return None;
        }

        let qualifier = prefix.as_deref().or(suffix.as_deref());
        let (hour, confidence, reason) = match qualifier {
            Some("subah" | "morning") => {
                let h = if raw_hour == 12 { 0 } else { raw_hour };
                (
                    h,
                    DueConfidence::Exact,
                    format!("parsed '{h:02}:{minute:02}' from Hinglish morning cue"),
                )
            }
            Some("shaam" | "evening" | "dopahar" | "afternoon" | "raat" | "night") => {
                let h = if (1..=11).contains(&raw_hour) {
                    raw_hour + 12
                } else {
                    raw_hour
                };
                (
                    h,
                    DueConfidence::Exact,
                    format!("parsed '{h:02}:{minute:02}' from Hinglish evening/night cue"),
                )
            }
            _ => {
                // Workday heuristic for `N baje`: 1..=7 => PM (13:00..=19:00), 8..=11 => AM, 12 => 12:00.
                let h = if (1..=7).contains(&raw_hour) {
                    raw_hour + 12
                } else {
                    raw_hour
                };
                (
                    h,
                    DueConfidence::Inferred,
                    format!(
                        "interpreted '{h:02}:{minute:02}' from '{}'",
                        full.as_str().trim()
                    ),
                )
            }
        };

        let time = Time::new(hour, minute, 0, 0).ok()?;
        return Some(TimeMatch {
            start: full.start(),
            end: full.end(),
            time,
            confidence,
            reason,
        });
    }

    if let Some(cap) = TIME_12H_RE.captures(text)
        && let Some(full) = cap.get(0)
    {
        let raw_hour: i8 = cap[1].parse().ok()?;
        let minute: i8 = cap
            .get(2)
            .and_then(|m| m.as_str().parse().ok())
            .unwrap_or(0);
        if !(1..=12).contains(&raw_hour) || !(0..=59).contains(&minute) {
            return None;
        }
        let is_pm = cap[3].eq_ignore_ascii_case("pm");
        let hour = match (raw_hour, is_pm) {
            (12, false) => 0,
            (12, true) => 12,
            (h, true) => h + 12,
            (h, false) => h,
        };
        let time = Time::new(hour, minute, 0, 0).ok()?;
        return Some(TimeMatch {
            start: full.start(),
            end: full.end(),
            time,
            confidence: DueConfidence::Exact,
            reason: format!("parsed explicit 12-hour time {:02}:{:02}", hour, minute),
        });
    }

    if let Some(cap) = TIME_24H_RE.captures(text)
        && let Some(full) = cap.get(0)
    {
        let hour: i8 = cap[1].parse().ok()?;
        let minute: i8 = cap[2].parse().ok()?;
        if !(0..=23).contains(&hour) || !(0..=59).contains(&minute) {
            return None;
        }
        let time = Time::new(hour, minute, 0, 0).ok()?;
        return Some(TimeMatch {
            start: full.start(),
            end: full.end(),
            time,
            confidence: DueConfidence::Exact,
            reason: format!("parsed explicit 24-hour time {:02}:{:02}", hour, minute),
        });
    }

    if let Some(cap) = EOD_RE.captures(text)
        && let Some(full) = cap.get(0)
    {
        return Some(TimeMatch {
            start: full.start(),
            end: full.end(),
            time: Time::constant(18, 0, 0, 0),
            confidence: DueConfidence::Inferred,
            reason: "inferred 18:00 from end-of-day expression".to_owned(),
        });
    }

    if let Some(cap) = PART_OF_DAY_RE.captures(text)
        && let Some(full) = cap.get(0)
    {
        let token = cap[1].to_ascii_lowercase();
        let (hour, desc) = match token.as_str() {
            "morning" | "subah" => (9, "inferred 09:00 from morning cue"),
            "afternoon" | "dopahar" => (14, "inferred 14:00 from afternoon cue"),
            "evening" | "shaam" => (18, "inferred 18:00 from evening cue"),
            "tonight" | "raat" => (20, "inferred 20:00 from night cue"),
            _ => return None,
        };
        return Some(TimeMatch {
            start: full.start(),
            end: full.end(),
            time: Time::constant(hour, 0, 0, 0),
            confidence: DueConfidence::Inferred,
            reason: desc.to_owned(),
        });
    }

    None
}

fn resolve_missing_year_date(base: Date, month: i8, day: i8) -> Option<Date> {
    if month == 2 && day == 29 {
        for offset in 0..=8i16 {
            let y = base.year() + offset;
            if let Ok(d) = Date::new(y, 2, 29)
                && d >= base
            {
                return Some(d);
            }
        }
        return None;
    }

    let current_year = Date::new(base.year(), month, day).ok()?;
    if current_year >= base {
        Some(current_year)
    } else {
        Date::new(base.year() + 1, month, day).ok()
    }
}

fn resolve_upcoming_weekday(base: Date, target: Weekday, next_prefix: bool) -> Option<Date> {
    let cur = base.weekday().to_monday_zero_offset();
    let dst = target.to_monday_zero_offset();
    let mut delta = (dst - cur).rem_euclid(7);
    if delta == 0 && next_prefix {
        delta = 7;
    }
    base.checked_add(i64::from(delta).days()).ok()
}

fn parse_weekday(raw: &str) -> Option<Weekday> {
    match raw.to_ascii_lowercase().as_str() {
        "mon" | "monday" => Some(Weekday::Monday),
        "tue" | "tues" | "tuesday" => Some(Weekday::Tuesday),
        "wed" | "wednesday" => Some(Weekday::Wednesday),
        "thu" | "thurs" | "thursday" => Some(Weekday::Thursday),
        "fri" | "friday" => Some(Weekday::Friday),
        "sat" | "saturday" => Some(Weekday::Saturday),
        "sun" | "sunday" => Some(Weekday::Sunday),
        _ => None,
    }
}

fn parse_month_name(raw: &str) -> Option<i8> {
    match raw.to_ascii_lowercase().get(..3)? {
        "jan" => Some(1),
        "feb" => Some(2),
        "mar" => Some(3),
        "apr" => Some(4),
        "may" => Some(5),
        "jun" => Some(6),
        "jul" => Some(7),
        "aug" => Some(8),
        "sep" => Some(9),
        "oct" => Some(10),
        "nov" => Some(11),
        "dec" => Some(12),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ist_ms(y: i16, m: i8, d: i8, hh: i8, mm: i8) -> i64 {
        let tz = TimeZone::get("Asia/Kolkata").unwrap();
        Date::new(y, m, d)
            .unwrap()
            .at(hh, mm, 0, 0)
            .to_zoned_datetime(tz)
            .unwrap()
            .timestamp()
            .as_millisecond()
    }

    fn ny_ms(y: i16, m: i8, d: i8, hh: i8, mm: i8) -> i64 {
        let tz = TimeZone::get("America/New_York").unwrap();
        Date::new(y, m, d)
            .unwrap()
            .at(hh, mm, 0, 0)
            .to_zoned_datetime(tz)
            .unwrap()
            .timestamp()
            .as_millisecond()
    }

    #[test]
    fn resolves_required_english_expressions_rel_to_message_timestamp() {
        // Saturday 2026-12-05 10:00 +05:30
        let ref_ms = ist_ms(2026, 12, 5, 10, 0);

        let today =
            parse_due_expression("I'll send it today", Some(ref_ms), "Asia/Kolkata").unwrap();
        assert_eq!(today.date, Some(Date::new(2026, 12, 5).unwrap()));
        assert_eq!(today.time, None);
        assert!(!today.has_explicit_time);

        let tmrw =
            parse_due_expression("I'll share tomorrow", Some(ref_ms), "Asia/Kolkata").unwrap();
        assert_eq!(tmrw.date, Some(Date::new(2026, 12, 6).unwrap()));
        assert_eq!(tmrw.time, None);

        let day_after =
            parse_due_expression("Deliver day after tomorrow", Some(ref_ms), "Asia/Kolkata")
                .unwrap();
        assert_eq!(day_after.date, Some(Date::new(2026, 12, 7).unwrap()));
        assert_eq!(day_after.time, None);

        let tonight =
            parse_due_expression("Will send tonight", Some(ref_ms), "Asia/Kolkata").unwrap();
        assert_eq!(tonight.date, Some(Date::new(2026, 12, 5).unwrap()));
        assert_eq!(tonight.time, Some(Time::constant(20, 0, 0, 0)));
        assert_eq!(tonight.confidence, DueConfidence::Inferred);

        let tmrw_morn =
            parse_due_expression("I'll email tomorrow morning", Some(ref_ms), "Asia/Kolkata")
                .unwrap();
        assert_eq!(tmrw_morn.date, Some(Date::new(2026, 12, 6).unwrap()));
        assert_eq!(tmrw_morn.time, Some(Time::constant(9, 0, 0, 0)));

        let eod = parse_due_expression("Complete EOD", Some(ref_ms), "Asia/Kolkata").unwrap();
        assert_eq!(eod.date, Some(Date::new(2026, 12, 5).unwrap()));
        assert_eq!(eod.time, Some(Time::constant(18, 0, 0, 0)));

        let by_fri =
            parse_due_expression("I'll deliver by Friday", Some(ref_ms), "Asia/Kolkata").unwrap();
        assert_eq!(by_fri.date, Some(Date::new(2026, 12, 11).unwrap()));
        assert_eq!(by_fri.time, None);

        let next_mon =
            parse_due_expression("Send updates next Monday", Some(ref_ms), "Asia/Kolkata").unwrap();
        assert_eq!(next_mon.date, Some(Date::new(2026, 12, 7).unwrap()));

        let fri_5pm =
            parse_due_expression("Share deck Friday 5pm", Some(ref_ms), "Asia/Kolkata").unwrap();
        assert_eq!(fri_5pm.date, Some(Date::new(2026, 12, 11).unwrap()));
        assert_eq!(fri_5pm.time, Some(Time::constant(17, 0, 0, 0)));
        assert_eq!(fri_5pm.confidence, DueConfidence::Exact);

        let tmrw_1700 = parse_due_expression(
            "Submit report tomorrow at 17:00",
            Some(ref_ms),
            "Asia/Kolkata",
        )
        .unwrap();
        assert_eq!(tmrw_1700.date, Some(Date::new(2026, 12, 6).unwrap()));
        assert_eq!(tmrw_1700.time, Some(Time::constant(17, 0, 0, 0)));
        assert_eq!(tmrw_1700.timestamp_ms, Some(ist_ms(2026, 12, 6, 17, 0)));

        let by_6pm =
            parse_due_expression("Will send by 6 PM", Some(ref_ms), "Asia/Kolkata").unwrap();
        assert_eq!(by_6pm.date, Some(Date::new(2026, 12, 5).unwrap()));
        assert_eq!(by_6pm.time, Some(Time::constant(18, 0, 0, 0)));
        assert_eq!(by_6pm.confidence, DueConfidence::Exact);
    }

    #[test]
    fn resolves_required_hinglish_expressions_cleanly() {
        let ref_ms = ist_ms(2026, 12, 5, 10, 0);

        let kal =
            parse_due_expression("Main kal bhej dunga", Some(ref_ms), "Asia/Kolkata").unwrap();
        assert_eq!(kal.date, Some(Date::new(2026, 12, 6).unwrap()));
        assert_eq!(kal.time, None);

        let kal_tak =
            parse_due_expression("Deck kal tak bhej dungi", Some(ref_ms), "Asia/Kolkata").unwrap();
        assert_eq!(kal_tak.date, Some(Date::new(2026, 12, 6).unwrap()));
        assert_eq!(kal_tak.time, None);

        let kal_shaam =
            parse_due_expression("Kal shaam share kar dunga", Some(ref_ms), "Asia/Kolkata")
                .unwrap();
        assert_eq!(kal_shaam.date, Some(Date::new(2026, 12, 6).unwrap()));
        assert_eq!(kal_shaam.time, Some(Time::constant(18, 0, 0, 0)));

        let parso = parse_due_expression("Parso de dunga", Some(ref_ms), "Asia/Kolkata").unwrap();
        assert_eq!(parso.date, Some(Date::new(2026, 12, 7).unwrap()));

        let parson =
            parse_due_expression("Parson complete kar dunga", Some(ref_ms), "Asia/Kolkata")
                .unwrap();
        assert_eq!(parson.date, Some(Date::new(2026, 12, 7).unwrap()));

        let aaj = parse_due_expression("Aaj bhej dunga", Some(ref_ms), "Asia/Kolkata").unwrap();
        assert_eq!(aaj.date, Some(Date::new(2026, 12, 5).unwrap()));
        assert_eq!(aaj.time, None);

        let aaj_shaam =
            parse_due_expression("Aaj shaam submit kar dungi", Some(ref_ms), "Asia/Kolkata")
                .unwrap();
        assert_eq!(aaj_shaam.date, Some(Date::new(2026, 12, 5).unwrap()));
        assert_eq!(aaj_shaam.time, Some(Time::constant(18, 0, 0, 0)));

        let mon_tak =
            parse_due_expression("Monday tak bhej denge", Some(ref_ms), "Asia/Kolkata").unwrap();
        assert_eq!(mon_tak.date, Some(Date::new(2026, 12, 7).unwrap()));
        assert_eq!(mon_tak.time, None);

        let fri_5 =
            parse_due_expression("Friday ko 5 baje bhej dunga", Some(ref_ms), "Asia/Kolkata")
                .unwrap();
        assert_eq!(fri_5.date, Some(Date::new(2026, 12, 11).unwrap()));
        assert_eq!(fri_5.time, Some(Time::constant(17, 0, 0, 0)));

        let kal_5_tak = parse_due_expression(
            "Kal 5 baje tak share kar dunga",
            Some(ref_ms),
            "Asia/Kolkata",
        )
        .unwrap();
        assert_eq!(kal_5_tak.date, Some(Date::new(2026, 12, 6).unwrap()));
        assert_eq!(kal_5_tak.time, Some(Time::constant(17, 0, 0, 0)));
        assert_eq!(
            kal_5_tak.original_text.to_ascii_lowercase(),
            "kal 5 baje tak"
        );
    }

    #[test]
    fn enforces_year_leap_year_week_boundary_dst_and_missing_ref_rules() {
        // Year rollover + week boundary
        let dec_30 = ist_ms(2026, 12, 30, 11, 0);
        let next_yr_mon =
            parse_due_expression("I'll send it next Monday", Some(dec_30), "Asia/Kolkata").unwrap();
        assert_eq!(next_yr_mon.date, Some(Date::new(2027, 1, 4).unwrap()));

        // Explicit invalid leap year date must fail cleanly rather than wrap.
        let invalid = analyze_due_expression("I'll submit on 29 Feb 2025", Some(dec_30), "UTC");
        assert!(invalid.parsed.is_none());
        assert!(invalid.has_ambiguous_or_invalid_hint);

        let valid_leap =
            parse_due_expression("Submit on 29 Feb 2028 10:00", Some(dec_30), "UTC").unwrap();
        assert_eq!(valid_leap.date, Some(Date::new(2028, 2, 29).unwrap()));

        // Missing reference timestamp must never invent relative dates from wall clock now().
        let missing_ref = analyze_due_expression("I'll send it kal tak", None, "UTC");
        assert!(missing_ref.parsed.is_none());
        assert!(missing_ref.has_ambiguous_or_invalid_hint);

        // DST jump test in America/New_York across March 2026 spring-forward (2026-03-08 02:00 doesn't exist)
        let ny_before_dst = ny_ms(2026, 3, 7, 14, 0);
        let dst_tomorrow = parse_due_expression(
            "I'll send it tomorrow at 09:00",
            Some(ny_before_dst),
            "America/New_York",
        )
        .unwrap();
        assert_eq!(dst_tomorrow.date, Some(Date::new(2026, 3, 8).unwrap()));
        assert_eq!(dst_tomorrow.timestamp_ms, Some(ny_ms(2026, 3, 8, 9, 0)));
    }
}
