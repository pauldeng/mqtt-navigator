//! Cron patterns of scheduled jobs: the six fields of the builder, their checks, and the next
//! times. No gpui types here, so tests can run it. The functions take the time zone and the time
//! as arguments: only the background tasks of the window read the system time zone.
//!
//! The rules (docs/plans/2026-11-27-clear-and-scheduled-publish.md, section 4.2):
//! - Each field is checked by an allow-list before `croner` sees it, because `croner` reads some
//!   odd tokens in silence (`JANFEB` as December, `L,LW`). We convert names to numbers ourselves,
//!   so `croner` gets numbers only.
//! - Each field is then parsed alone (the other fields are `*`), so an error shows under the
//!   right field. Then the whole pattern is parsed.

use croner::parser::{CronParser, Seconds, Year};
use croner::{Cron, errors::CronError};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};

/// The most times that one background calculation returns for a job.
pub const MAX_TIMES: usize = 8;
/// The times that the builder shows.
pub const PREVIEW_TIMES: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Second,
    Minute,
    Hour,
    Day,
    Month,
    Weekday,
}

pub type Fields = [String; 6];

impl Field {
    pub const ALL: [Field; 6] = [
        Field::Second,
        Field::Minute,
        Field::Hour,
        Field::Day,
        Field::Month,
        Field::Weekday,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Field::Second => "Second",
            Field::Minute => "Minute",
            Field::Hour => "Hour",
            Field::Day => "Day of month",
            Field::Month => "Month",
            Field::Weekday => "Day of week",
        }
    }

    /// The allowed values, shown under the label.
    pub fn range_text(self) -> &'static str {
        match self {
            Field::Second | Field::Minute => "0–59",
            Field::Hour => "0–23",
            Field::Day => "1–31",
            Field::Month => "1–12 or JAN–DEC",
            Field::Weekday => "0–7 or SUN–SAT",
        }
    }

    fn bounds(self) -> (u32, u32) {
        match self {
            Field::Second | Field::Minute => (0, 59),
            Field::Hour => (0, 23),
            Field::Day => (1, 31),
            Field::Month => (1, 12),
            Field::Weekday => (0, 7),
        }
    }

    fn names(self) -> &'static [&'static str] {
        match self {
            Field::Month => &[
                "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
            ],
            Field::Weekday => &["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"],
            _ => &[],
        }
    }

    /// The first number of the names: JAN is 1, SUN is 0.
    fn first_name_value(self) -> u32 {
        match self {
            Field::Month => 1,
            _ => 0,
        }
    }

    /// The help for the focused field: one line for each form, each with an example that is
    /// valid in this field.
    pub fn help(self) -> &'static [&'static str] {
        match self {
            Field::Second => &[
                "*  every second",
                "30  at second 30",
                "10-20  from second 10 to 20",
                "0,15,30,45  at these seconds",
                "*/10  every 10 seconds",
            ],
            Field::Minute => &[
                "*  every minute",
                "5  at minute 5",
                "0-29  from minute 0 to 29",
                "0,15,30,45  at these minutes",
                "*/15  every 15 minutes",
                "0-30/10  every 10 minutes from 0 to 30",
            ],
            Field::Hour => &[
                "*  every hour",
                "9  at 09:00 to 09:59",
                "9-17  from 09:00 to 17:59",
                "8,12,18  at these hours",
                "*/2  every 2 hours",
            ],
            Field::Day => &[
                "*  every day",
                "1  on day 1 of the month",
                "1-7  from day 1 to 7",
                "1,15  on day 1 and day 15",
                "*/5  every 5 days",
                "L  the last day of the month",
                "LW  the last weekday of the month",
                "15W  the weekday nearest to the 15th",
            ],
            Field::Month => &[
                "*  every month",
                "JAN  in January",
                "6-8  from June to August",
                "1,4,7,10  in these months",
                "*/3  every 3 months",
            ],
            Field::Weekday => &[
                "*  every day of the week",
                "MON  on Monday (0 or 7 is Sunday)",
                "MON-FRI  from Monday to Friday",
                "SAT,SUN  on Saturday and Sunday",
                "*/2  every 2nd day of the week",
                "5L  the last Friday of the month",
                "1#2  the second Monday of the month",
            ],
        }
    }
}

/// The most characters of one field and of a paste (the checks run on the UI thread).
pub const MAX_FIELD: usize = 100;
const MAX_PASTE: usize = 1000;
const PASTE_ERROR: &str = "Use 6 fields (or 5 without seconds).";

/// The note under the help when both day fields are set.
pub const OR_NOTE: &str = "The job runs when the day of month OR the day of week matches.";

/// "Start from" choices. The text is the six fields.
pub const PRESETS: [(&str, &str); 7] = [
    ("Every 10 seconds", "*/10 * * * * *"),
    ("Every minute", "0 * * * * *"),
    ("Every 15 minutes", "0 */15 * * * *"),
    ("Every hour", "0 0 * * * *"),
    ("Every day at 09:00", "0 0 9 * * *"),
    ("Weekdays at 09:00", "0 0 9 * * MON-FRI"),
    ("First day of the month at 00:00", "0 0 0 1 * *"),
];

/// A new job starts with this: every minute.
pub const DEFAULT_EXPR: &str = "0 * * * * *";

pub fn fields_of(expr: &str) -> Fields {
    let mut it = expr.split_whitespace().map(str::to_string);
    std::array::from_fn(|_| it.next().unwrap_or_default())
}

pub fn expression(f: &Fields) -> String {
    f.iter().map(|s| s.trim()).collect::<Vec<_>>().join(" ")
}

/// The aliases, as six fields.
fn alias(text: &str) -> Option<&'static str> {
    Some(match text.to_ascii_lowercase().as_str() {
        "@hourly" => "0 0 * * * *",
        "@daily" => "0 0 0 * * *",
        "@weekly" => "0 0 0 * * 0",
        "@monthly" => "0 0 0 1 * *",
        "@yearly" | "@annually" => "0 0 0 1 1 *",
        _ => return None,
    })
}

/// The text of the clipboard as six fields. Any white space separates the fields. A 5-field text
/// gets second 0. `Err` is the text for the user, and the fields stay as they are.
pub fn paste(text: &str) -> Result<Fields, &'static str> {
    // A real pattern is short. A huge text is not a pattern, and it is not worth the work.
    if text.len() > MAX_PASTE {
        return Err(PASTE_ERROR);
    }
    let parts: Vec<&str> = text.split_whitespace().collect();
    if parts.iter().any(|p| p.len() > MAX_FIELD) {
        return Err("A field is too long (at most 100 characters).");
    }
    match parts.as_slice() {
        [one] if alias(one).is_some() => Ok(fields_of(alias(one).unwrap_or(DEFAULT_EXPR))),
        [_, _, _, _, _] => {
            let mut f = fields_of(&parts.join(" "));
            f.rotate_right(1);
            f[0] = "0".to_string();
            Ok(f)
        }
        [_, _, _, _, _, _] => Ok(fields_of(&parts.join(" "))),
        _ => Err(PASTE_ERROR),
    }
}

const NOT_HERE: &str = "Not supported here.";

/// A value of the field: a number, or a name that this field knows. `at_end` is the end of a
/// range: SUN is 7 there if the range starts after Sunday.
fn value(field: Field, s: &str, start: Option<u32>) -> Result<u32, String> {
    let (lo, hi) = field.bounds();
    let n = if let Some(i) = field.names().iter().position(|n| *n == s) {
        let n = field.first_name_value() + i as u32;
        // SUN ends a range that starts after Sunday: MON-SUN is 1-7.
        if field == Field::Weekday && n == 0 && start.is_some_and(|a| a > 0) {
            7
        } else {
            n
        }
    } else if !s.is_empty() && s.len() <= 3 && s.bytes().all(|b| b.is_ascii_digit()) {
        s.parse::<u32>().map_err(|_| NOT_HERE.to_string())?
    } else {
        return Err(NOT_HERE.into());
    };
    if (lo..=hi).contains(&n) {
        Ok(n)
    } else {
        Err(format!("Use {lo} to {hi}."))
    }
}

/// One item of a list: `*`, `V`, `V-V`, `*/N` or `V-V/N`, as numbers.
fn item(field: Field, s: &str) -> Result<String, String> {
    if s.is_empty() {
        return Err("Remove the empty item.".into());
    }
    let (range, step) = match s.split_once('/') {
        Some((r, n)) => (r, Some(n)),
        None => (s, None),
    };
    let step = match step {
        None => None,
        Some(n) => {
            let ok = !n.is_empty() && n.len() <= 5 && n.bytes().all(|b| b.is_ascii_digit());
            match n.parse::<u32>() {
                Ok(n) if ok && n >= 1 => Some(n),
                _ => return Err("A step is a whole number from 1.".into()),
            }
        }
    };
    let body = if range == "*" {
        // `croner` reads a bare `*` as a whole field only: in a list it is every value.
        if step.is_some() { "*" } else { "*/1" }.to_string()
    } else if range == "?" || (step.is_some() && !range.contains('-')) {
        // `?` has no place in a list or a step, and a step needs `*` or a range (`5/15`).
        return Err(NOT_HERE.into());
    } else if let Some((a, b)) = range.split_once('-') {
        let a = value(field, a, None)?;
        let b = value(field, b, Some(a))?;
        if a > b {
            return Err("A range goes up: its start is after its end.".into());
        }
        format!("{a}-{b}")
    } else {
        value(field, range, None)?.to_string()
    };
    Ok(match step {
        Some(n) => format!("{body}/{n}"),
        None => body,
    })
}

/// The special forms that stand alone in a field: Day `L`, `LW`, `15W`; Weekday `5L`, `1#2`.
fn extra(field: Field, s: &str) -> Option<Result<String, String>> {
    match field {
        Field::Day => {
            if s == "L" || s == "LW" {
                return Some(Ok(s.to_string()));
            }
            let day = s.strip_suffix('W')?;
            if day.is_empty() || day.len() > 2 || !day.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            Some(value(field, day, None).map(|d| format!("{d}W")))
        }
        Field::Weekday => {
            let (day, tail) = if let Some(d) = s.strip_suffix('L') {
                (d, "L".to_string())
            } else {
                let (d, n) = s.split_once('#')?;
                match n {
                    "1" | "2" | "3" | "4" | "5" => (d, format!("#{n}")),
                    _ => return None,
                }
            };
            // A single weekday only: no range, no list, no step.
            if day.is_empty() || day.contains(['-', ',', '/', '*', '?']) {
                return None;
            }
            Some(value(field, day, None).map(|d| format!("{}{tail}", d % 7)))
        }
        _ => None,
    }
}

/// The text of one field as the numbers that `croner` gets. `Err` is the text for the user.
pub fn normalize(field: Field, text: &str) -> Result<String, String> {
    let s = text.trim().to_ascii_uppercase();
    if s.is_empty() {
        return Err("Type a value.".into());
    }
    if s.contains(char::is_whitespace) {
        return Err("Use no spaces.".into());
    }
    if s.len() > MAX_FIELD {
        return Err(format!("Use at most {MAX_FIELD} characters."));
    }
    if s == "*" || s == "?" {
        // `?` is the same as `*`, and only the two day fields have it.
        return match (s.as_str(), field) {
            ("?", Field::Day | Field::Weekday) | ("*", _) => Ok(s),
            _ => Err(NOT_HERE.into()),
        };
    }
    if let Some(r) = extra(field, &s) {
        return r;
    }
    // An odd special form in a list or a range is not an item.
    s.split(',')
        .map(|i| item(field, i))
        .collect::<Result<Vec<_>, _>>()
        .map(|v| v.join(","))
}

pub fn parser() -> CronParser {
    CronParser::builder()
        .seconds(Seconds::Optional)
        .year(Year::Disallowed)
        .build()
}

fn parse_numbers(n: &[String; 6]) -> Result<Cron, CronError> {
    parser().parse(&n.join(" "))
}

/// The result of the checks.
#[derive(Debug)]
pub struct Checked {
    /// The error of each field, for its place under the field.
    pub errors: [Option<String>; 6],
    /// The error of the whole pattern when every field is fine alone.
    pub whole: Option<String>,
    /// The pattern, when all checks pass.
    pub cron: Option<Cron>,
}

impl Checked {
    pub fn ok(&self) -> bool {
        self.cron.is_some()
    }
}

/// Checks the six fields: the allow-list, then each field alone, then the whole pattern.
pub fn check(fields: &Fields) -> Checked {
    let mut errors: [Option<String>; 6] = Default::default();
    let mut numbers: [String; 6] = Default::default();
    for (i, field) in Field::ALL.into_iter().enumerate() {
        match normalize(field, &fields[i]) {
            Ok(n) => numbers[i] = n,
            Err(e) => errors[i] = Some(e),
        }
    }
    // Each field alone, with `*` in the others: the error of `croner` shows under its field.
    for i in 0..6 {
        if errors[i].is_some() {
            continue;
        }
        let mut probe: [String; 6] = std::array::from_fn(|_| "*".to_string());
        probe[i] = numbers[i].clone();
        if let Err(e) = parse_numbers(&probe) {
            errors[i] = Some(croner_text(&e));
        }
    }
    if errors.iter().any(Option::is_some) {
        return Checked {
            errors,
            whole: None,
            cron: None,
        };
    }
    match parse_numbers(&numbers) {
        Ok(cron) => Checked {
            errors,
            whole: None,
            cron: Some(cron),
        },
        Err(e) => Checked {
            errors,
            whole: Some(croner_text(&e)),
            cron: None,
        },
    }
}

fn croner_text(e: &CronError) -> String {
    match e {
        CronError::ComponentError(t) | CronError::InvalidPattern(t) => t.clone(),
        other => other.to_string(),
    }
}

/// Both day fields are set (not `*` or `?`): `croner` uses the OR rule.
pub fn both_days_set(fields: &Fields) -> bool {
    let set = |s: &str| !matches!(s.trim(), "*" | "?");
    set(&fields[3]) && set(&fields[5])
}

/// A time of a pattern in the local time zone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Occurrence {
    pub at: Timestamp,
    /// "Mon 30 Nov 2026 09:00:00"
    pub full: String,
    /// "Mon 30 Nov 09:00:00"
    pub short: String,
}

fn occurrence(z: &ZonedDateTime) -> Occurrence {
    Occurrence {
        at: z.timestamp(),
        full: z.strftime("%a %-d %b %Y %H:%M:%S").to_string(),
        short: z.strftime("%a %-d %b %H:%M:%S").to_string(),
    }
}

/// The name of the time zone for the line above the list.
pub fn zone_name(tz: &TimeZone) -> String {
    match tz.iana_name() {
        Some(name) => name.to_string(),
        None => Timestamp::now()
            .to_zoned_datetime(tz.clone())
            .strftime("%Z")
            .to_string(),
    }
}

/// Up to `n` times of the pattern after `after` (not at `after`), in the zone `tz`. An empty
/// list means that no time exists, also when `croner` gives up its search for an impossible
/// date.
pub fn occurrences(cron: &Cron, tz: &TimeZone, after: Timestamp, n: usize) -> Vec<Occurrence> {
    let mut at = after.to_zoned_datetime(tz.clone());
    let mut out = Vec::with_capacity(n);
    while out.len() < n {
        match cron.find_next_occurrence(&at, false) {
            Ok(next) => {
                out.push(occurrence(&next));
                at = next;
            }
            Err(_) => break,
        }
    }
    out
}

/// "in 14 h 2 min": the time until `secs` from now, in the two largest units.
pub fn relative(secs: i64) -> String {
    let secs = secs.max(0);
    let (d, h, m, s) = (
        secs / 86_400,
        secs % 86_400 / 3600,
        secs % 3600 / 60,
        secs % 60,
    );
    match (d, h, m) {
        (0, 0, 0) => format!("in {s} s"),
        (0, 0, _) => format!("in {m} min {s} s"),
        (0, _, _) => format!("in {h} h {m} min"),
        _ => format!("in {d} d {h} h"),
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use super::*;

    fn f(expr: &str) -> Fields {
        fields_of(expr)
    }

    fn ok(expr: &str) -> String {
        let c = check(&f(expr));
        assert!(c.ok(), "{expr}: {:?} {:?}", c.errors, c.whole);
        let n: Vec<String> = Field::ALL
            .iter()
            .zip(f(expr))
            .map(|(fl, t)| normalize(*fl, &t).expect("normal"))
            .collect();
        n.join(" ")
    }

    /// The index of the field that has an error, and that no other field has one.
    fn bad(expr: &str) -> usize {
        let c = check(&f(expr));
        assert!(!c.ok(), "{expr} passed");
        let at: Vec<usize> = (0..6).filter(|i| c.errors[*i].is_some()).collect();
        assert_eq!(at.len(), 1, "{expr}: {:?}", c.errors);
        at[0]
    }

    #[test]
    fn the_allow_list_converts_names_to_numbers() {
        assert_eq!(ok("0 0 9 * * WED"), "0 0 9 * * 3");
        assert_eq!(ok("0 0 9 * * mon-fri"), "0 0 9 * * 1-5");
        assert_eq!(ok("0 0 9 * * MON-SUN"), "0 0 9 * * 1-7");
        assert_eq!(ok("0 0 9 * * SUN-SUN"), "0 0 9 * * 0-0");
        assert_eq!(ok("0 0 9 * * SUN"), "0 0 9 * * 0");
        assert_eq!(ok("0 0 9 * * SAT,SUN"), "0 0 9 * * 6,0");
        assert_eq!(ok("0 0 0 1 JAN-mar *"), "0 0 0 1 1-3 *");
        assert_eq!(ok("0 0 0 L * *"), "0 0 0 L * *");
        assert_eq!(ok("0 0 0 LW * *"), "0 0 0 LW * *");
        assert_eq!(ok("0 0 0 15w * *"), "0 0 0 15W * *");
        assert_eq!(ok("0 0 9 * * 5L"), "0 0 9 * * 5L");
        assert_eq!(ok("0 0 9 * * FRI#2"), "0 0 9 * * 5#2");
        assert_eq!(ok("0 0 9 * * 1#2"), "0 0 9 * * 1#2");
        assert_eq!(ok("0 0 9 * * SUNL"), "0 0 9 * * 0L");
        assert_eq!(
            ok("*/10 0-30/10 8,12,18 1,15 */3 *"),
            "*/10 0-30/10 8,12,18 1,15 */3 *"
        );
        assert_eq!(ok("0 0 0 ? * *"), "0 0 0 ? * *");
        assert_eq!(ok("0 0 0 * * ?"), "0 0 0 * * ?");
    }

    #[test]
    fn a_wrong_field_shows_its_own_error_and_no_other() {
        // (pattern, index of the field with the error)
        for (expr, at) in [
            ("0 0 9 * * 5#L", 5),
            ("0 0 9 * * MON-FRI#2", 5),
            ("0 0 9 * * FRI-MON", 5),
            ("0 0 9 * * +MON", 5),
            ("0 0 0 15W20 * *", 3),
            ("0 0 0 L,LW * *", 3),
            ("0 0 0 1 JANFEB *", 4),
            ("0 5/15 * * * *", 1),
            ("0 0 0 * JAN-MON *", 4),
            ("0 0 MON * * *", 2),
            ("0 0 0 1,,2 * *", 3),
            ("60 * * * * *", 0),
            ("0 0 24 * * *", 2),
            ("0 0 0 0 * *", 3),
            ("0 0 0 * 13 *", 4),
            ("0 0 0 * * 8", 5),
            ("0 */0 * * * *", 1),
            ("0 0 0 * * 5#6", 5),
            ("0 0 0 L-3 * *", 3),
            ("0 0 0 * * 1,2#2", 5),
            ("? 0 0 * * *", 0),
            ("0 0 0 1,? * *", 3),
            ("0 0 0 * * -1", 5),
            ("0 0 0 W * *", 3),
            ("0 0 0 32W * *", 3),
        ] {
            assert_eq!(bad(expr), at, "{expr}");
        }
        // An empty field.
        let mut e = f("0 * * * * *");
        e[1] = "  ".into();
        let c = check(&e);
        assert_eq!(c.errors[1].as_deref(), Some("Type a value."));
        assert!(c.errors.iter().filter(|e| e.is_some()).count() == 1);
        // White space inside a field.
        e[1] = "1 2".into();
        assert_eq!(check(&e).errors[1].as_deref(), Some("Use no spaces."));
    }

    #[test]
    fn a_pattern_that_never_matches_has_no_times() {
        let berlin = TimeZone::get("Europe/Berlin").expect("zone");
        let c = check(&f("0 0 0 30 2 *"));
        // The fields are fine alone. Whether croner refuses the whole or gives no time, the
        // result is the same for the user: no times.
        match c.cron {
            Some(cron) => assert!(
                occurrences(
                    &cron,
                    &berlin,
                    Timestamp::from_second(1_700_000_000).expect("time"),
                    5
                )
                .is_empty()
            ),
            None => assert!(c.whole.is_some()),
        }
    }

    #[test]
    fn paste_takes_six_fields_five_fields_aliases_and_any_white_space() {
        assert_eq!(paste("0 0 9 * * MON-FRI"), Ok(f("0 0 9 * * MON-FRI")));
        assert_eq!(paste("0 9 * * MON-FRI"), Ok(f("0 0 9 * * MON-FRI")));
        assert_eq!(paste("*/5\t*  *\n*\r\n* *\n"), Ok(f("*/5 * * * * *")));
        assert_eq!(paste("* * * * *"), Ok(f("0 * * * * *")));
        for (text, want) in [
            ("@hourly", "0 0 * * * *"),
            ("@DAILY", "0 0 0 * * *"),
            ("@Weekly", "0 0 0 * * 0"),
            ("@monthly", "0 0 0 1 * *"),
            ("@yearly", "0 0 0 1 1 *"),
            ("@annually", "0 0 0 1 1 *"),
        ] {
            assert_eq!(paste(text), Ok(f(want)), "{text}");
            assert!(check(&f(want)).ok());
        }
        assert_eq!(
            paste("@weekly").map(|f| f[5].clone()),
            Ok("0".to_string()),
            "@weekly is Sunday"
        );
        // A wrong count, a year field, an unknown alias, empty text.
        for text in [
            "",
            "* * * *",
            "0 0 0 1 1 * 2030",
            "@reboot",
            "@hourly x",
            "1 2 3 4 5 6 7 8",
        ] {
            assert_eq!(
                paste(text),
                Err("Use 6 fields (or 5 without seconds)."),
                "{text:?}"
            );
        }
    }

    #[test]
    fn every_preset_is_a_valid_pattern() {
        for (name, expr) in PRESETS {
            assert!(check(&f(expr)).ok(), "{name}");
            assert_eq!(expression(&f(expr)), expr);
        }
        assert!(check(&f(DEFAULT_EXPR)).ok());
    }

    #[test]
    fn both_day_fields_set_is_the_or_rule() {
        assert!(!both_days_set(&f("0 0 9 * * MON")));
        assert!(!both_days_set(&f("0 0 9 15 * *")));
        assert!(!both_days_set(&f("0 0 9 ? * 1")));
        assert!(both_days_set(&f("0 0 9 15 * MON")));
    }

    fn berlin() -> TimeZone {
        TimeZone::get("Europe/Berlin").expect("zone")
    }

    fn ts(s: &str) -> Timestamp {
        Timestamp::from_str(s).expect("time")
    }

    /// The times of a pattern as local text, `"2026-12-06 09:00:00"` style.
    fn times(expr: &str, tz: &TimeZone, after: &str, n: usize) -> Vec<String> {
        let cron = check(&f(expr)).cron.expect("pattern");
        occurrences(&cron, tz, ts(after), n)
            .into_iter()
            .map(|o| {
                o.at.to_zoned_datetime(tz.clone())
                    .strftime("%Y-%m-%d %H:%M:%S")
                    .to_string()
            })
            .collect()
    }

    #[test]
    fn the_next_times_match_numbers_that_were_worked_out_by_hand() {
        let utc = TimeZone::UTC;
        // 2026-11-30 is a Monday. After Mon 08:59:59: Mon 09:00, then Tue ... Fri, then Mon.
        let want: Vec<String> = [
            "2026-11-30 09:00:00",
            "2026-12-01 09:00:00",
            "2026-12-02 09:00:00",
            "2026-12-03 09:00:00",
            "2026-12-04 09:00:00",
            "2026-12-07 09:00:00",
        ]
        .map(String::from)
        .to_vec();
        for expr in ["0 0 9 * * MON-FRI", "0 0 9 * * 1-5", "0 0 9 * * mon-fri"] {
            assert_eq!(times(expr, &utc, "2026-11-30T08:59:59Z", 6), want, "{expr}");
        }
        // SUN-SUN and 0 and 7 are Sunday only. MON-SUN is every day.
        for expr in [
            "0 0 0 * * SUN-SUN",
            "0 0 0 * * 0",
            "0 0 0 * * 7",
            "0 0 0 * * SUN",
        ] {
            assert_eq!(
                times(expr, &utc, "2026-11-30T00:00:00Z", 2),
                ["2026-12-06 00:00:00", "2026-12-13 00:00:00"],
                "{expr}"
            );
        }
        assert_eq!(
            times("0 0 0 * * MON-SUN", &utc, "2026-11-30T00:00:00Z", 3),
            [
                "2026-12-01 00:00:00",
                "2026-12-02 00:00:00",
                "2026-12-03 00:00:00"
            ]
        );
        // L: the last day. 5L: the last Friday. 1#2: the second Monday. 15W: 15 Nov 2026 is
        // a Sunday, so the nearest weekday is Monday 16.
        assert_eq!(
            times("0 0 0 L * *", &utc, "2026-11-01T00:00:00Z", 2),
            ["2026-11-30 00:00:00", "2026-12-31 00:00:00"]
        );
        assert_eq!(
            times("0 0 0 * * 5L", &utc, "2026-11-01T00:00:00Z", 1),
            ["2026-11-27 00:00:00"]
        );
        assert_eq!(
            times("0 0 0 * * 1#2", &utc, "2026-11-01T00:00:00Z", 1),
            ["2026-11-09 00:00:00"]
        );
        assert_eq!(
            times("0 0 0 15W * *", &utc, "2026-11-01T00:00:00Z", 1),
            ["2026-11-16 00:00:00"]
        );
        // The OR rule: day 15 or Monday.
        assert_eq!(
            times("0 0 0 15 * MON", &utc, "2026-11-01T00:00:00Z", 4),
            [
                "2026-11-02 00:00:00",
                "2026-11-09 00:00:00",
                "2026-11-15 00:00:00",
                "2026-11-16 00:00:00"
            ]
        );
        // The seconds field: from 5 fields (second 0), and a step.
        assert_eq!(
            times("*/20 * * * * *", &utc, "2026-11-30T10:00:00Z", 3),
            [
                "2026-11-30 10:00:20",
                "2026-11-30 10:00:40",
                "2026-11-30 10:01:00"
            ]
        );
    }

    #[test]
    fn a_time_is_never_the_start_time() {
        let utc = TimeZone::UTC;
        assert_eq!(
            times("* * * * * *", &utc, "2026-11-30T10:00:00Z", 2),
            ["2026-11-30 10:00:01", "2026-11-30 10:00:02"]
        );
        // A start in the middle of a second: the same second does not count (lookback 0).
        assert_eq!(
            times("* * * * * *", &utc, "2026-11-30T10:00:00.4Z", 1),
            ["2026-11-30 10:00:01"]
        );
    }

    #[test]
    fn dst_a_time_in_the_skipped_hour_fires_once_after_the_gap() {
        // Berlin 2026-03-29: 02:00 CET jumps to 03:00 CEST. 02:30 does not exist.
        let tz = berlin();
        let got = times("0 30 2 * * *", &tz, "2026-03-28T12:00:00Z", 3);
        assert_eq!(got.len(), 3);
        assert_eq!(
            got.iter().filter(|t| t.starts_with("2026-03-29")).count(),
            1,
            "{got:?}"
        );
        assert_eq!(
            got[0],
            "2026-03-28 02:30:00"
                .replace("28", "29")
                .replace("02:30:00", "03:00:00"),
            "{got:?}"
        );
        assert_eq!(got[1], "2026-03-30 02:30:00");
        // The same for Sydney: 2026-10-04 02:00 AEST jumps to 03:00 AEDT.
        let sydney = TimeZone::get("Australia/Sydney").expect("zone");
        let got = times("0 30 2 * * *", &sydney, "2026-10-03T00:00:00Z", 3);
        assert_eq!(
            got.iter().filter(|t| t.starts_with("2026-10-04")).count(),
            1,
            "{got:?}"
        );
        assert_eq!(got[0], "2026-10-04 03:00:00");
    }

    #[test]
    fn dst_a_fixed_time_in_the_repeated_hour_fires_once() {
        // Berlin 2026-10-25: 03:00 CEST goes back to 02:00 CET. 02:30 happens twice.
        let tz = berlin();
        let got = times("0 30 2 * * *", &tz, "2026-10-24T12:00:00Z", 3);
        assert_eq!(
            got.iter().filter(|t| t.starts_with("2026-10-25")).count(),
            1,
            "{got:?}"
        );
        assert_eq!(got.len(), 3);
        assert_eq!(got[1], "2026-10-26 02:30:00");
        // Sydney 2026-04-05: 03:00 AEDT goes back to 02:00 AEST.
        let sydney = TimeZone::get("Australia/Sydney").expect("zone");
        let got = times("0 30 2 * * *", &sydney, "2026-04-04T00:00:00Z", 3);
        assert_eq!(
            got.iter().filter(|t| t.starts_with("2026-04-05")).count(),
            1,
            "{got:?}"
        );
    }

    #[test]
    fn dst_an_interval_pattern_fires_on_real_instants() {
        // `*/30` minutes: every 30 real minutes, across both changes of Berlin and of Sydney.
        for (tz, from, n) in [
            (berlin(), "2026-03-28T20:00:00Z", 100),
            (berlin(), "2026-10-24T20:00:00Z", 100),
            (
                TimeZone::get("Australia/Sydney").expect("zone"),
                "2026-04-04T00:00:00Z",
                100,
            ),
            (
                TimeZone::get("Australia/Sydney").expect("zone"),
                "2026-10-03T00:00:00Z",
                100,
            ),
        ] {
            let cron = check(&f("0 */30 * * * *")).cron.expect("pattern");
            let got = occurrences(&cron, &tz, ts(from), n);
            assert_eq!(got.len(), n);
            for w in got.windows(2) {
                assert_eq!(
                    w[1].at.as_second() - w[0].at.as_second(),
                    1800,
                    "{} then {}",
                    w[0].full,
                    w[1].full
                );
            }
        }
    }

    #[test]
    fn relative_time_uses_the_two_largest_units() {
        assert_eq!(relative(5), "in 5 s");
        assert_eq!(relative(125), "in 2 min 5 s");
        assert_eq!(relative(14 * 3600 + 2 * 60 + 9), "in 14 h 2 min");
        assert_eq!(relative(3 * 86_400 + 4 * 3600 + 59), "in 3 d 4 h");
        assert_eq!(relative(-3), "in 0 s");
    }

    #[test]
    fn the_text_of_a_time_has_weekday_date_and_seconds() {
        let utc = TimeZone::UTC;
        let cron = check(&f("0 0 9 * * *")).cron.expect("pattern");
        let o = &occurrences(&cron, &utc, ts("2026-11-30T08:00:00Z"), 1)[0];
        assert_eq!(o.full, "Mon 30 Nov 2026 09:00:00");
        assert_eq!(o.short, "Mon 30 Nov 09:00:00");
    }

    #[test]
    fn a_wildcard_in_a_list_and_a_long_step_pass_and_a_huge_field_does_not() {
        // `croner` reads `*` in a list as an error: it becomes `*/1` (every value).
        assert_eq!(ok("0 *,5 * * * *"), "0 */1,5 * * * *");
        assert_eq!(ok("0 */1000 * * * *"), "0 */1000 * * * *");
        assert_eq!(ok("*/10000 * * * * *"), "*/10000 * * * * *");
        assert_eq!(
            paste(&format!("{} 0 * * * *", "1,".repeat(60))),
            Err("A field is too long (at most 100 characters).")
        );
        let mut e = f("0 * * * * *");
        e[1] = "0-59,".repeat(100);
        assert_eq!(
            check(&e).errors[1].as_deref(),
            Some("Use at most 100 characters.")
        );
        assert_eq!(
            paste(&"0 ".repeat(1000)),
            Err("Use 6 fields (or 5 without seconds).")
        );
    }
}
