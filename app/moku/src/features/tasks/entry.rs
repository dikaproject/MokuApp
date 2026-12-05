//! What the words of a new task say: `Revisi landing page @Studio_Rana ~3j jam 4` is the task
//! "Revisi landing page" for the client "Studio Rana", estimated at three hours, due at 04:00 (if
//! that is the next 04:00 that makes sense, see `today::due`). The card's field, the Today tab's
//! field, the launcher's `todo` / `tugas` and `mokuctl todo add` all read the same words here. Pure:
//! the clock is an argument and nothing is read from the system.
//!
//! * `@word` is the client; `_` in it is a space (`@Studio_Rana`). Only the first one counts, a
//!   later `@word` stays in the title. The `@` must start the word (`admin@contoh.com` is text), and
//!   the name needs a letter or a digit (`@!!` is text).
//! * `~<number><unit>` is the estimate: the unit follows the number (`~2j`, `~90m`, `~1,5j`,
//!   `~1.5h`) or comes as the next word (`~2 jam`, `~90 mnt`, `~45 min`). Units, any case:
//!   `j` `jam` `h` `hr` `hrs` `hour` `hours` for hours, `m` `mnt` `menit` `min` `mins` `minute`
//!   `minutes` for minutes. The first one that reads as an estimate counts: 1 minute to 100 hours,
//!   anything else (`~50rb`, `~3`, a lone `~`) stays in the title.
//! * What is left goes to the due-time parser (`today::due`), which cuts out its own words.
//!
//! A title that ends up empty (`@Studio_Rana ~3j` alone) is returned empty: the caller refuses it
//! ("Nama task kosong") and keeps what was typed.
//!
//! With `[tasks] enabled = false` the list is the 0.4 to-do, which only knew the due time: the
//! callers then use [`parse_due_only`], and `@` and `~` words stay in the title.

use chrono::{Local, NaiveDateTime, TimeZone};

use super::store::{MAX_TODO_CHARS, clean_client, valid_estimate};
use crate::features::today::due;

/// Only this many characters of the words are read (a pipe client could send a megabyte).
const MAX_INPUT_CHARS: usize = MAX_TODO_CHARS * 2;

/// A task as typed, before it is added.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub title: String,
    pub client: Option<String>,
    pub estimate_min: Option<u32>,
    /// When to remind (Unix seconds).
    pub due: Option<i64>,
}

/// Read the words (see the module docs). `now` is local wall-clock time.
pub fn parse(text: &str, now: NaiveDateTime) -> Entry {
    read(text, now, true)
}

/// Read only the due time out of the words, as the 0.4 to-do did: `@word` and `~2j` stay in the
/// title and no client or estimate is set. For `[tasks] enabled = false`.
pub fn parse_due_only(text: &str, now: NaiveDateTime) -> Entry {
    read(text, now, false)
}

fn read(text: &str, now: NaiveDateTime, extract: bool) -> Entry {
    let capped: String = text.chars().take(MAX_INPUT_CHARS).collect();
    let words: Vec<&str> = capped.split_whitespace().collect();
    let (mut client, mut estimate_min) = (None, None);
    let mut rest: Vec<&str> = Vec::with_capacity(words.len());
    let mut i = 0;
    while i < words.len() {
        if !extract {
            rest.push(words[i]);
            i += 1;
        } else if client.is_none()
            && let Some(c) = client_of(words[i])
        {
            client = Some(c);
            i += 1;
        } else if estimate_min.is_none()
            && let Some((minutes, used)) = estimate_of(words[i], words.get(i + 1).copied())
        {
            estimate_min = Some(minutes);
            i += used;
        } else {
            rest.push(words[i]);
            i += 1;
        }
    }
    let rest = rest.join(" ");
    let (title, due_at) = if rest.is_empty() {
        (rest, None)
    } else {
        let parsed = due::parse(&rest, now);
        (parsed.title, parsed.due.and_then(unix_of))
    };
    Entry { title, client, estimate_min, due: due_at }
}

/// What a chip of the card's add field stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Client,
    Estimate,
    Due,
}

/// `text` without the words that gave `part`: what the ✕ on a filled chip does to a field that
/// has the words in it. The other words keep their order, except for `Due`, whose words are cut out
/// by the due-time parser: what is left of the title comes first, then the client and the estimate.
pub fn without(text: &str, now: NaiveDateTime, part: Part) -> String {
    let capped: String = text.chars().take(MAX_INPUT_CHARS).collect();
    let words: Vec<&str> = capped.split_whitespace().collect();
    let (mut client, mut estimate) = (false, false);
    // Every word in its place, minus the ones of `part`; the words that are neither a client nor an
    // estimate (for the due parser); and the client / estimate words a due cut must leave alone.
    let (mut out, mut plain, mut marked): (Vec<&str>, Vec<&str>, Vec<&str>) = (vec![], vec![], vec![]);
    let mut i = 0;
    while i < words.len() {
        let (kind, used) = if !client && client_of(words[i]).is_some() {
            (Some(Part::Client), 1)
        } else if !estimate && let Some((_, used)) = estimate_of(words[i], words.get(i + 1).copied()) {
            (Some(Part::Estimate), used)
        } else {
            (None, 1)
        };
        let these = &words[i..i + used];
        match kind {
            Some(Part::Client) => client = true,
            Some(Part::Estimate) => estimate = true,
            _ => plain.extend(these),
        }
        if kind != Some(part) {
            out.extend(these);
            if kind.is_some() {
                marked.extend(these);
            }
        }
        i += used;
    }
    if part != Part::Due {
        return out.join(" ");
    }
    let title = if plain.is_empty() { String::new() } else { due::parse(&plain.join(" "), now).title };
    std::iter::once(title.as_str()).chain(marked.iter().copied()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ")
}

/// Unix time of a local wall-clock time (the earlier one when the clock was set back).
fn unix_of(dt: NaiveDateTime) -> Option<i64> {
    Local.from_local_datetime(&dt).earliest().map(|d| d.timestamp())
}

/// `@Studio_Rana,` -> `Studio Rana`.
fn client_of(word: &str) -> Option<String> {
    let name = word.strip_prefix('@')?.trim_end_matches([',', ';', ':', '.', '!', '?']);
    if name.contains('@') || !name.chars().any(char::is_alphanumeric) {
        return None;
    }
    clean_client(&name.replace('_', " "))
}

/// `~90m` (or `~2` with the unit in `next`): the minutes, and how many words it used.
fn estimate_of(word: &str, next: Option<&str>) -> Option<(u32, usize)> {
    let body = word.strip_prefix('~')?;
    let split = body.find(|c: char| !(c.is_ascii_digit() || c == ',' || c == '.')).unwrap_or(body.len());
    let (number, unit) = body.split_at(split);
    let value = number_of(number)?;
    let (unit, used) = if unit.is_empty() { (next?, 2) } else { (unit, 1) };
    // A float to integer cast saturates, so a huge value is just out of range.
    let minutes = (value * unit_minutes(unit)?).round() as u32;
    valid_estimate(minutes).map(|m| (m, used))
}

/// `2`, `1,5`, `1.5`: digits, and digits after the separator when there is one.
fn number_of(s: &str) -> Option<f64> {
    let (int, frac) = match s.split_once([',', '.']) {
        Some((int, frac)) => (int, Some(frac)),
        None => (s, None),
    };
    let digits = |d: &str| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit());
    if !digits(int) || frac.is_some_and(|f| !digits(f)) {
        return None;
    }
    format!("{int}.{}", frac.unwrap_or("0")).parse().ok()
}

/// Minutes in one of a unit's words (Indonesian or English, any case).
fn unit_minutes(unit: &str) -> Option<f64> {
    match unit.trim_end_matches([',', ';', '.', '!', '?']).to_lowercase().as_str() {
        "j" | "jam" | "h" | "hr" | "hrs" | "hour" | "hours" => Some(60.0),
        "m" | "mnt" | "menit" | "min" | "mins" | "minute" | "minutes" => Some(1.0),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use chrono::{Local, NaiveDate, TimeZone};

    use super::*;

    /// Wednesday 2026-11-25 10:00.
    fn now() -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 11, 25).unwrap().and_hms_opt(10, 0, 0).unwrap()
    }

    fn due_of(e: &Entry) -> String {
        Local.timestamp_opt(e.due.expect("a due time"), 0).single().unwrap().naive_local().to_string()
    }

    #[test]
    fn client_and_estimate_are_pulled_out() {
        let e = parse("Revisi landing page @Studio_Rana ~3j", now());
        assert_eq!(e.title, "Revisi landing page");
        assert_eq!(e.client.as_deref(), Some("Studio Rana"));
        assert_eq!(e.estimate_min, Some(180));
        assert_eq!(e.due, None);
    }

    #[test]
    fn estimate_units() {
        for (words, minutes) in [
            ("~2j", 120),
            ("~2 jam", 120),
            ("~90m", 90),
            ("~90 mnt", 90),
            ("~1,5j", 90),
            ("~1.5h", 90),
            ("~45 min", 45),
            // The rest of the vocabulary, either language, any case, glued or spaced.
            ("~30 menit", 30),
            ("~2h", 120),
            ("~2 hours", 120),
            ("~1 hour", 60),
            ("~3 hrs", 180),
            ("~20 mins", 20),
            ("~20 minutes", 20),
            ("~0,5 jam", 30),
            ("~2J", 120),
            ("~45 MIN", 45),
            ("~100j", 6000),
            ("~1m", 1),
        ] {
            let e = parse(&format!("tulis laporan {words}"), now());
            assert_eq!(e.estimate_min, Some(minutes), "{words}");
            assert_eq!(e.title, "tulis laporan", "the estimate leaves the title: {words}");
        }
        // It may sit anywhere in the words.
        let e = parse("~2j tulis laporan", now());
        assert_eq!((e.title.as_str(), e.estimate_min), ("tulis laporan", Some(120)));
        let e = parse("tulis ~2j laporan", now());
        assert_eq!((e.title.as_str(), e.estimate_min), ("tulis laporan", Some(120)));
    }

    #[test]
    fn something_that_only_looks_like_an_estimate_stays_in_the_title() {
        for text in [
            "bayar ~50rb",       // not a time unit
            "bayar ~3",          // a number alone is not a duration
            "bayar ~jam",        // a unit alone neither
            "bayar ~0m",         // nothing to estimate
            "bayar ~101j",       // above the 6000 minute ceiling
            "bayar ~2 kg",       // the next word is not a unit
            "bayar a~2j",        // the tilde is not at the start of the word
            "bayar ~1.2.3j",     // not a number
            "bayar ~-2j",        // not a number
            "bayar ~1,j",        // not a number
        ] {
            let e = parse(text, now());
            assert_eq!(e.estimate_min, None, "{text}");
            assert_eq!(e.title, text, "{text}");
        }
        // The first estimate that reads as one wins; a later one stays text.
        let e = parse("a ~2j ~3j", now());
        assert_eq!((e.title.as_str(), e.estimate_min), ("a ~3j", Some(120)));
        // A word that is not one is skipped, a later one still counts.
        let e = parse("a ~50rb ~1j", now());
        assert_eq!((e.title.as_str(), e.estimate_min), ("a ~50rb", Some(60)));
    }

    #[test]
    fn email_and_lone_tilde_stay_in_title() {
        let e = parse("kirim ke admin@contoh.com ~", now());
        assert_eq!(e.client, None);
        assert_eq!(e.estimate_min, None);
        assert_eq!(e.title, "kirim ke admin@contoh.com ~");
        // A lone @ and an @ with nothing to name stay as well.
        for text in ["a @", "a @_", "a @!!", "a @@x", "a @x@y.com"] {
            let e = parse(text, now());
            assert_eq!((e.client, e.title.as_str()), (None, text), "{text}");
        }
    }

    #[test]
    fn first_client_wins() {
        let e = parse("a @satu @dua", now());
        assert_eq!(e.client.as_deref(), Some("satu"));
        assert_eq!(e.title, "a @dua");
    }

    #[test]
    fn client_names() {
        // `_` is a space, as typed otherwise; trailing punctuation is not part of the name.
        let e = parse("@Kopi_Senja, revisi menu", now());
        assert_eq!((e.client.as_deref(), e.title.as_str()), (Some("Kopi Senja"), "revisi menu"));
        let e = parse("revisi @Kopi__Senja.", now());
        assert_eq!((e.client.as_deref(), e.title.as_str()), (Some("Kopi Senja"), "revisi"));
        // Dots, dashes and digits are part of a name.
        let e = parse("buat logo @PT.Maju-2 cepat", now());
        assert_eq!((e.client.as_deref(), e.title.as_str()), (Some("PT.Maju-2"), "buat logo cepat"));
        // A very long name is cut to 60 characters (the title keeps the rest of the words).
        let e = parse(&format!("a @{}", "k".repeat(100)), now());
        assert_eq!(e.client.as_deref().map(|c| c.chars().count()), Some(60));
    }

    #[test]
    fn due_still_parsed() {
        let e = parse("rapat jam 3 @Kopi_Senja", now());
        assert_eq!(e.title, "rapat");
        assert_eq!(e.client.as_deref(), Some("Kopi Senja"));
        assert_eq!(due_of(&e), "2026-11-25 15:00:00");
        // All three together, in any order; the estimate is not read as a time ("2 jam" is not "in 2 hours").
        let e = parse("kirim laporan besok 09:00 ~2 jam @Studio_Rana", now());
        assert_eq!(e.title, "kirim laporan");
        assert_eq!((e.client.as_deref(), e.estimate_min), (Some("Studio Rana"), Some(120)));
        assert_eq!(due_of(&e), "2026-11-26 09:00:00");
        // No time words: no due time, whatever else is typed.
        assert_eq!(parse("beli kopi @Toko ~10m", now()).due, None);
        // Only a time: the words stay, as for every entry point before.
        let e = parse("jam 3", now());
        assert_eq!((e.title.as_str(), e.due.is_some()), ("jam 3", true));
    }

    #[test]
    fn due_only_leaves_the_client_and_the_estimate_in_the_title() {
        // The 0.4 to-do (`[tasks] enabled = false`) only knew the due time.
        let e = parse_due_only("revisi @x ~2j", now());
        assert_eq!(e, Entry { title: "revisi @x ~2j".into(), client: None, estimate_min: None, due: None });
        let e = parse_due_only("rapat jam 3 @Kopi_Senja ~2 jam", now());
        assert_eq!((e.title.as_str(), e.client.as_deref(), e.estimate_min), ("rapat @Kopi_Senja ~2 jam", None, None));
        assert_eq!(due_of(&e), "2026-11-25 15:00:00", "the due time is still read");
        // The same words with the feature on.
        let e = parse("rapat jam 3 @Kopi_Senja ~2 jam", now());
        assert_eq!((e.title.as_str(), e.client.as_deref(), e.estimate_min), ("rapat", Some("Kopi Senja"), Some(120)));
        // Whitespace is still normalised, an empty text is still empty.
        assert_eq!(parse_due_only("  a   @x ", now()).title, "a @x");
        assert_eq!(parse_due_only("   ", now()).title, "");
    }

    #[test]
    fn plain_text_is_just_a_title() {
        let e = parse("  Bayar   tagihan\tinternet ", now());
        assert_eq!(e, Entry { title: "Bayar tagihan internet".into(), client: None, estimate_min: None, due: None });
        assert_eq!(parse("", now()).title, "");
        assert_eq!(parse("   ", now()).title, "");
    }

    #[test]
    fn nothing_left_for_a_title_leaves_it_empty() {
        // The caller refuses it ("Nama task kosong") and keeps what was typed.
        let e = parse("@Studio_Rana ~3j", now());
        assert_eq!(e.title, "");
        assert_eq!((e.client.as_deref(), e.estimate_min), (Some("Studio Rana"), Some(180)));
    }

    #[test]
    fn a_chip_takes_its_words_out_of_the_field() {
        let n = now();
        assert_eq!(without("Revisi @Studio_Rana ~2j", n, Part::Client), "Revisi ~2j");
        assert_eq!(without("Revisi @Studio_Rana ~2j", n, Part::Estimate), "Revisi @Studio_Rana");
        // A two-word estimate goes as a whole; only the first client counts, the second stays text.
        assert_eq!(without("Revisi ~2 jam logo", n, Part::Estimate), "Revisi logo");
        assert_eq!(without("a @satu @dua", n, Part::Client), "a @dua");
        // Words that only look like a client or an estimate stay.
        assert_eq!(without("kirim ke admin@contoh.com ~50rb", n, Part::Client), "kirim ke admin@contoh.com ~50rb");
        assert_eq!(without("bayar ~50rb", n, Part::Estimate), "bayar ~50rb");
        // The due time: its words go (the parser knows them), the client and estimate stay.
        assert_eq!(without("Balas email jam 4 @Rana ~15m", n, Part::Due), "Balas email @Rana ~15m");
        assert_eq!(without("Balas email besok 09:00", n, Part::Due), "Balas email");
        // Nothing to take out: the words as they are (whitespace normalised).
        assert_eq!(without("  Revisi   logo ", n, Part::Client), "Revisi logo");
        assert_eq!(without("", n, Part::Due), "");
        // The strip is a removal and nothing else: it never repeats, re-orders or invents words, also when the
        // field holds an earlier draft that has the same words (typed twice, then the cross on a chip).
        let twice = "Revisi laporan ~90mRevisi laporan @Kopi_Senja ~90m";
        assert_eq!(without(twice, n, Part::Client), "Revisi laporan ~90mRevisi laporan ~90m");
        assert_eq!(without(&without(twice, n, Part::Client), n, Part::Client), "Revisi laporan ~90mRevisi laporan ~90m", "again: nothing more to take out");
        // A unit glued to the next word is no estimate (so it is not taken out, and the real one after it is).
        let e = parse("Revisi laporan ~90mRevisi laporan ~90m", n);
        assert_eq!((e.title.as_str(), e.estimate_min), ("Revisi laporan ~90mRevisi laporan", Some(90)));
        assert_eq!(without("Revisi laporan ~90mRevisi laporan ~90m", n, Part::Estimate), "Revisi laporan ~90mRevisi laporan");
        // The words of every part together are the whole field.
        let all = "Revisi @Studio_Rana ~2 jam besok 09:00";
        let rest = without(&without(&without(all, n, Part::Client), n, Part::Estimate), n, Part::Due);
        assert_eq!(rest, "Revisi");
    }

    #[test]
    fn a_huge_text_is_bounded() {
        let e = parse(&format!("{} @a ~1j", "x".repeat(100_000)), now());
        assert!(e.title.chars().count() <= MAX_INPUT_CHARS);
    }
}
