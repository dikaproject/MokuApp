//! Unit and currency conversion for the launcher: `10 km ke mil`, `5 kg in lb`, `30 c to f`,
//! `1,5 jam ke menit`, `100 usd ke idr`. Pure and offline, like `calc.rs`.
//!
//! # What is understood
//!
//! `<number> <unit> <connector> <unit>`. The connector is `ke`, `to`, `in`, `into`, `jadi`,
//! `menjadi`, `dalam`, `=` or an arrow; the number may be glued to the unit (`10km`, `30°c`), may
//! have a sign, and may have a decimal comma or point. A single `,` or `.` is the decimal one (as in
//! the calculator, so `1.5` and `1,5` are both one and a half); two or more are thousands
//! separators when they sit in groups of three (`1.000.000`, `1.234,56`, `1,234.56`). A currency
//! symbol in front works too (`$100 ke idr`, `Rp 50.000 to usd`).
//!
//! * **Units**: length, mass, temperature, volume, time and data size, with Indonesian and English
//!   names (`kaki`, `inci`, `ons`, `kuintal`, `sdt`, `sdm`, `menit`, `jam`, `detik`, `hari`, ...).
//!   The category is found from the *pair*: `m` is a meter next to `km` and a minute next to `jam`;
//!   `oz` is a mass next to `g` and a fluid ounce next to `ml`.
//! * **Assumptions** (shown in the result row where they matter, see [`note`]): data sizes count in
//!   1024s, as Windows does (`1 GB = 1024 MB`); a month is 30.4375 days and a year 365.25 days;
//!   gallons, pints, quarts, cups, fluid ounces, teaspoons and tablespoons are the US ones; `mil` is
//!   the mile.
//! * **Currency**: only with a rate Moku already has. The Hari ini chip (`glance`) fetches one pair
//!   (default USD to IDR) when it is switched on; this module converts that pair, in both
//!   directions, and nothing else. It never asks anything over the network. Any other pair, no
//!   rate yet, or the chip being off, is said in the result row instead of guessing.
//!
//! A query only counts as a conversion when *all* of it fits the pattern with units on both sides, so
//! an app search like `3d builder` or `2 in 1 laptop` stays a search. While a target is still
//! being typed (`10 km ke`) a hint row shows what can follow.

use super::calc;
use super::matcher::fold;

/// What a unit measures.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Cat {
    Length,
    Mass,
    Temperature,
    Volume,
    Time,
    Data,
}

impl Cat {
    /// The kind of measure, for messages: (Indonesian, English).
    pub fn label(self) -> (&'static str, &'static str) {
        match self {
            Cat::Length => ("panjang", "length"),
            Cat::Mass => ("massa", "mass"),
            Cat::Temperature => ("suhu", "temperature"),
            Cat::Volume => ("volume", "volume"),
            Cat::Time => ("waktu", "time"),
            Cat::Data => ("data", "data"),
        }
    }
}

/// One unit of measure.
#[derive(Debug, PartialEq)]
pub struct Unit {
    pub cat: Cat,
    /// As shown: (Indonesian, English).
    pub sym: (&'static str, &'static str),
    /// How many base units (meter, gram, liter, second, byte) one of these is. Not used for temperature.
    pub per: f64,
    /// What the user may type (lower case, no accents, no dots, no spaces).
    pub names: &'static [&'static str],
}

const fn unit(cat: Cat, sym: (&'static str, &'static str), per: f64, names: &'static [&'static str]) -> Unit {
    Unit { cat, sym, per, names }
}

const KIB: f64 = 1024.0;

#[rustfmt::skip]
pub static UNITS: &[Unit] = &[
    // length (meter)
    unit(Cat::Length, ("mm", "mm"), 0.001, &["mm", "milimeter", "millimeter", "millimetre", "millimeters", "millimetres"]),
    unit(Cat::Length, ("cm", "cm"), 0.01, &["cm", "sentimeter", "centimeter", "centimetre", "centimeters", "centimetres"]),
    unit(Cat::Length, ("m", "m"), 1.0, &["m", "meter", "metre", "meters", "metres", "mtr"]),
    unit(Cat::Length, ("km", "km"), 1000.0, &["km", "kilometer", "kilometre", "kilometers", "kilometres"]),
    unit(Cat::Length, ("inci", "in"), 0.0254, &["in", "inch", "inches", "inci"]),
    unit(Cat::Length, ("kaki", "ft"), 0.3048, &["ft", "foot", "feet", "kaki"]),
    unit(Cat::Length, ("yard", "yd"), 0.9144, &["yd", "yard", "yards"]),
    unit(Cat::Length, ("mil", "mi"), 1609.344, &["mi", "mil", "mile", "miles"]),
    // mass (gram)
    unit(Cat::Mass, ("mg", "mg"), 0.001, &["mg", "miligram", "milligram", "milligrams"]),
    unit(Cat::Mass, ("g", "g"), 1.0, &["g", "gr", "gram", "grams"]),
    unit(Cat::Mass, ("kg", "kg"), 1000.0, &["kg", "kgs", "kilo", "kilos", "kilogram", "kilograms"]),
    unit(Cat::Mass, ("ons", "ons"), 100.0, &["ons"]),
    unit(Cat::Mass, ("kuintal", "quintal"), 100_000.0, &["kuintal", "quintal"]),
    unit(Cat::Mass, ("ton", "tonne"), 1_000_000.0, &["ton", "tons", "tonne", "tonnes"]),
    unit(Cat::Mass, ("oz", "oz"), 28.349_523_125, &["oz", "ounce", "ounces", "onz"]),
    unit(Cat::Mass, ("lb", "lb"), 453.592_37, &["lb", "lbs", "pound", "pounds"]),
    // temperature (through Celsius; `per` is not used)
    unit(Cat::Temperature, ("°C", "°C"), 1.0, &["c", "celsius", "celcius", "degc"]),
    unit(Cat::Temperature, ("°F", "°F"), 1.0, &["f", "fahrenheit", "degf"]),
    unit(Cat::Temperature, ("K", "K"), 1.0, &["k", "kelvin"]),
    // volume (liter); the US customary ones
    unit(Cat::Volume, ("ml", "ml"), 0.001, &["ml", "mililiter", "milliliter", "millilitre", "milliliters", "cc", "cm3"]),
    unit(Cat::Volume, ("L", "L"), 1.0, &["l", "lt", "ltr", "liter", "litre", "liters", "litres"]),
    unit(Cat::Volume, ("m³", "m³"), 1000.0, &["m3"]),
    unit(Cat::Volume, ("sdt", "tsp"), 0.004_928_921_593_75, &["tsp", "teaspoon", "teaspoons", "sdt"]),
    unit(Cat::Volume, ("sdm", "tbsp"), 0.014_786_764_781_25, &["tbsp", "tablespoon", "tablespoons", "sdm"]),
    unit(Cat::Volume, ("fl oz", "fl oz"), 0.029_573_529_562_5, &["floz", "fluidounce", "fluidounces", "oz"]),
    unit(Cat::Volume, ("cup", "cup"), 0.236_588_236_5, &["cup", "cups"]),
    unit(Cat::Volume, ("pint", "pt"), 0.473_176_473, &["pt", "pint", "pints"]),
    unit(Cat::Volume, ("quart", "qt"), 0.946_352_946, &["qt", "quart", "quarts"]),
    unit(Cat::Volume, ("galon", "gal"), 3.785_411_784, &["gal", "gallon", "gallons", "galon"]),
    // time (second)
    unit(Cat::Time, ("md", "ms"), 0.001, &["ms", "msec", "milidetik", "millisecond", "milliseconds"]),
    unit(Cat::Time, ("detik", "s"), 1.0, &["s", "sec", "secs", "second", "seconds", "detik", "dtk", "det"]),
    unit(Cat::Time, ("menit", "min"), 60.0, &["m", "min", "mins", "minute", "minutes", "menit", "mnt"]),
    unit(Cat::Time, ("jam", "h"), 3600.0, &["h", "hr", "hrs", "hour", "hours", "jam", "j"]),
    unit(Cat::Time, ("hari", "day"), 86_400.0, &["day", "days", "hari"]),
    unit(Cat::Time, ("minggu", "wk"), 604_800.0, &["wk", "wks", "week", "weeks", "minggu", "pekan"]),
    unit(Cat::Time, ("bulan", "mo"), 2_629_800.0, &["mo", "month", "months", "bulan"]),
    unit(Cat::Time, ("tahun", "yr"), 31_557_600.0, &["yr", "yrs", "year", "years", "tahun", "thn"]),
    // data size (byte), in 1024s like Windows
    unit(Cat::Data, ("bit", "bit"), 0.125, &["bit", "bits"]),
    unit(Cat::Data, ("B", "B"), 1.0, &["b", "byte", "bytes"]),
    unit(Cat::Data, ("KB", "KB"), KIB, &["kb", "kib", "kilobyte", "kilobytes", "kibibyte"]),
    unit(Cat::Data, ("MB", "MB"), KIB * KIB, &["mb", "mib", "megabyte", "megabytes", "mebibyte"]),
    unit(Cat::Data, ("GB", "GB"), KIB * KIB * KIB, &["gb", "gib", "gigabyte", "gigabytes", "gibibyte"]),
    unit(Cat::Data, ("TB", "TB"), KIB * KIB * KIB * KIB, &["tb", "tib", "terabyte", "terabytes", "tebibyte"]),
    unit(Cat::Data, ("PB", "PB"), KIB * KIB * KIB * KIB * KIB, &["pb", "pib", "petabyte", "petabytes", "pebibyte"]),
];

/// Currencies the exchange-rate service (Frankfurter, the ECB's reference rates) knows, plus a
/// few words. A code is a currency only when it is in this list.
const CURRENCIES: &[&str] = &[
    "AUD", "BGN", "BRL", "CAD", "CHF", "CNY", "CZK", "DKK", "EUR", "GBP", "HKD", "HUF", "IDR", "ILS", "INR", "ISK", "JPY", "KRW", "MXN", "MYR", "NOK", "NZD", "PHP", "PLN", "RON", "SEK", "SGD", "THB", "TRY",
    "USD", "ZAR",
];
/// Words for a currency (lower case).
const CURRENCY_WORDS: &[(&str, &str)] = &[("rupiah", "IDR"), ("dolar", "USD"), ("dollar", "USD"), ("dollars", "USD"), ("euro", "EUR"), ("yen", "JPY"), ("ringgit", "MYR")];

/// Words between the two units.
const CONNECTORS: &[&str] = &["ke", "to", "in", "into", "jadi", "menjadi", "dalam"];

/// One side of a conversion.
#[derive(Clone, Debug, PartialEq)]
pub enum Side {
    Unit(&'static Unit),
    /// A 3-letter upper-case currency code.
    Money(String),
}

/// What a query that looks like a conversion is.
#[derive(Clone, Debug, PartialEq)]
pub enum Parsed {
    Ready { value: f64, from: Side, to: Side },
    /// Both sides are known but measure different things (`10 km ke kg`).
    Mismatch { from: Side, to: Side },
    /// `10 km ke`: the target is still to be typed.
    NeedTarget { value: f64, from: Side },
}

// ---- reading the query -----------------------------------------------------------------------------

/// The number in front of `s`, its digits as written, and what follows it. `-5`, `+5`, `1,5`, `.5`,
/// `1.000.000`, `1.234,56`.
fn split_number(s: &str) -> Option<(f64, &str, &str)> {
    let s = s.trim_start();
    let first = s.chars().next()?;
    let (neg, body) = match first {
        '-' | '−' | '–' => (true, &s[first.len_utf8()..]),
        '+' => (false, &s[1..]),
        _ => (false, s),
    };
    let end = body.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == ',')).unwrap_or(body.len());
    // A separator right before the unit ("10, km") is not part of the number.
    let num = body[..end].trim_end_matches(['.', ',']);
    let v = parse_number(num)?;
    Some((if neg { -v } else { v }, num, &body[num.len()..]))
}

/// Rupiah have no decimals: `Rp 50.000` is fifty thousand, not fifty. A single point followed by
/// exactly three digits, read as thousands, for amounts that are rupiah.
fn rupiah_thousands(raw: &str) -> Option<f64> {
    let (a, b) = raw.split_once('.')?;
    let digits = |s: &str| s.chars().all(|c| c.is_ascii_digit());
    ((1..=3).contains(&a.len()) && b.len() == 3 && digits(a) && digits(b)).then(|| format!("{a}{b}").parse().ok()).flatten()
}

/// Digits with `.` / `,` separators (no sign). One separator is the decimal one; several are
/// thousands separators in groups of three, with the last one decimal when the kinds are mixed.
fn parse_number(s: &str) -> Option<f64> {
    if !s.chars().any(|c| c.is_ascii_digit()) {
        return None;
    }
    let seps: Vec<char> = s.chars().filter(|c| *c == '.' || *c == ',').collect();
    let (int, frac, thousands) = match seps.len() {
        0 => (s, "", None),
        1 => {
            let (i, f) = s.split_once(['.', ','])?;
            (i, f, None)
        }
        _ => {
            let last = *seps.last()?;
            let others = &seps[..seps.len() - 1];
            if others.iter().all(|c| *c == last) {
                // "1.000.000": every separator is a thousands one.
                (s, "", Some(last))
            } else if others.iter().all(|c| *c != last) && others.iter().all(|c| *c == others[0]) {
                // "1.234,56" / "1,234.56": the last one is the decimal point.
                let (i, f) = s.rsplit_once(last)?;
                (i, f, Some(others[0]))
            } else {
                return None;
            }
        }
    };
    let int_digits: String = match thousands {
        None => int.to_string(),
        Some(t) => {
            let groups: Vec<&str> = int.split(t).collect();
            let ok = groups.iter().enumerate().all(|(i, g)| g.chars().all(|c| c.is_ascii_digit()) && if i == 0 { (1..=3).contains(&g.len()) } else { g.len() == 3 });
            if !ok {
                return None;
            }
            groups.concat()
        }
    };
    if !frac.chars().all(|c| c.is_ascii_digit()) || !int_digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let text = format!("{}.{}", if int_digits.is_empty() { "0" } else { &int_digits }, if frac.is_empty() { "0" } else { frac });
    text.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// A currency symbol in front (`$100`, `Rp 50.000`, `€5`): its code and what follows it.
fn strip_currency_prefix(q: &str) -> (Option<&'static str>, &str) {
    let t = q.trim_start();
    for (sym, code) in [('$', "USD"), ('€', "EUR"), ('£', "GBP"), ('¥', "JPY")] {
        if let Some(r) = t.strip_prefix(sym) {
            return (Some(code), r.trim_start());
        }
    }
    if t.len() >= 2 && t.is_char_boundary(2) && t[..2].eq_ignore_ascii_case("rp") && !t[2..].chars().next().is_some_and(char::is_alphabetic) {
        return (Some("IDR"), t[2..].trim_start_matches('.').trim_start());
    }
    (None, t)
}

/// The words of what follows the number, folded, with the degree sign and trailing dots gone.
fn tokens(rest: &str) -> Vec<String> {
    let spaced = rest.replace('→', " ke ").replace("->", " ke ").replace("=>", " ke ").replace('=', " ke ");
    spaced
        .split_whitespace()
        .map(|t| fold(t).replace(['°', 'º', '˚'], "").replace('³', "3").trim_end_matches('.').to_string())
        .filter(|t| !t.is_empty())
        .collect()
}

/// What a group of one or two words may mean.
struct Candidates {
    units: Vec<&'static Unit>,
    money: Option<String>,
}

fn candidates(words: &[String]) -> Option<Candidates> {
    let word = match words {
        [w] => w.clone(),
        // "fl oz", "fluid ounce": two words that are one name.
        [a, b] => format!("{a}{b}"),
        _ => return None,
    };
    let units: Vec<&'static Unit> = UNITS.iter().filter(|u| u.names.contains(&word.as_str())).collect();
    let upper = word.to_ascii_uppercase();
    let money = CURRENCIES.iter().find(|c| **c == upper).map(|c| c.to_string()).or_else(|| CURRENCY_WORDS.iter().find(|(w, _)| *w == word).map(|(_, c)| c.to_string()));
    (!units.is_empty() || money.is_some()).then_some(Candidates { units, money })
}

impl Candidates {
    /// The side to show when nothing pairs it with another.
    fn first(&self) -> Option<Side> {
        self.units.iter().copied().min_by_key(|u| u.cat).map(Side::Unit).or_else(|| self.money.clone().map(Side::Money))
    }
}

/// Pair two candidate sets: the units of one category, else two currencies, else a mismatch.
fn pair(from: &Candidates, to: &Candidates) -> Option<(Side, Side, bool)> {
    let mut cats: Vec<Cat> = from.units.iter().map(|u| u.cat).collect();
    cats.sort();
    for cat in cats {
        if let (Some(a), Some(b)) = (from.units.iter().copied().find(|u| u.cat == cat), to.units.iter().copied().find(|u| u.cat == cat)) {
            return Some((Side::Unit(a), Side::Unit(b), true));
        }
    }
    if let (Some(a), Some(b)) = (&from.money, &to.money) {
        return Some((Side::Money(a.clone()), Side::Money(b.clone()), true));
    }
    Some((from.first()?, to.first()?, false))
}

/// Is `q` a conversion, or the start of one? `None` for everything else (it is then searched).
pub fn parse(q: &str) -> Option<Parsed> {
    let (prefix, rest) = strip_currency_prefix(q.trim());
    let (mut value, raw, rest) = split_number(rest)?;
    let mut words = tokens(rest);
    if let Some(code) = prefix {
        words.insert(0, code.to_ascii_lowercase());
    }
    for i in 1..words.len() {
        if !CONNECTORS.contains(&words[i].as_str()) {
            continue;
        }
        let Some(from) = candidates(&words[..i]) else { continue };
        if from.units.is_empty() && from.money.as_deref() == Some("IDR") {
            if let Some(thousands) = rupiah_thousands(raw) {
                value = if value < 0.0 { -thousands } else { thousands };
            }
        }
        let target = &words[i + 1..];
        if target.is_empty() {
            return Some(Parsed::NeedTarget { value, from: from.first()? });
        }
        let to = candidates(target)?;
        let (a, b, same) = pair(&from, &to)?;
        return Some(if same { Parsed::Ready { value, from: a, to: b } } else { Parsed::Mismatch { from: a, to: b } });
    }
    None
}

// ---- computing -------------------------------------------------------------------------------------

fn to_celsius(v: f64, u: &Unit) -> f64 {
    match u.sym.0 {
        "°F" => (v - 32.0) * 5.0 / 9.0,
        "K" => v - 273.15,
        _ => v,
    }
}

fn from_celsius(c: f64, u: &Unit) -> f64 {
    match u.sym.0 {
        "°F" => c * 9.0 / 5.0 + 32.0,
        "K" => c + 273.15,
        _ => c,
    }
}

/// `value` of unit `from` in unit `to` (the same category).
pub fn convert_units(value: f64, from: &Unit, to: &Unit) -> f64 {
    if from.cat == Cat::Temperature {
        from_celsius(to_celsius(value, from), to)
    } else {
        value * from.per / to.per
    }
}

/// What Moku knows about exchange rates right now (filled by the launcher from the Hari ini chip's
/// state and `[glance]`; this module never fetches anything).
#[derive(Clone, Debug, PartialEq)]
pub struct Rates {
    /// The chip is switched on (`glance.rate`): the service runs and refreshes the rate.
    pub on: bool,
    /// The configured pair: what one unit of `base` is worth in `quote`.
    pub base: String,
    pub quote: String,
    /// That rate, once the service has fetched it.
    pub value: Option<f64>,
}

/// Why there is no number.
#[derive(Clone, Debug, PartialEq)]
pub enum Why {
    /// The exchange-rate chip is off: Moku fetches no rate.
    Off,
    /// The chip is on but the rate has not arrived (yet).
    Waiting { base: String, quote: String },
    /// A rate for another pair is the only one Moku has.
    OtherPair { base: String, quote: String },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// The converted value, and for currencies the rate that was used (`base`, `quote`, 1 base = x quote).
    Value { number: f64, rate: Option<(String, String, f64)> },
    NoRate(Why),
    /// The result does not fit a number.
    Range,
}

pub fn evaluate(value: f64, from: &Side, to: &Side, rates: &Rates) -> Outcome {
    let finite = |n: f64, rate| if n.is_finite() { Outcome::Value { number: if n == 0.0 { 0.0 } else { n }, rate } } else { Outcome::Range };
    match (from, to) {
        (Side::Unit(a), Side::Unit(b)) if a.cat == b.cat => finite(convert_units(value, a, b), None),
        (Side::Money(a), Side::Money(b)) if a == b => finite(value, None),
        (Side::Money(a), Side::Money(b)) => {
            if !rates.on {
                return Outcome::NoRate(Why::Off);
            }
            let forward = *a == rates.base && *b == rates.quote;
            let backward = *a == rates.quote && *b == rates.base;
            if !forward && !backward {
                return Outcome::NoRate(Why::OtherPair { base: rates.base.clone(), quote: rates.quote.clone() });
            }
            match rates.value.filter(|r| r.is_finite() && *r > 0.0) {
                None => Outcome::NoRate(Why::Waiting { base: rates.base.clone(), quote: rates.quote.clone() }),
                Some(r) => finite(if forward { value * r } else { value / r }, Some((rates.base.clone(), rates.quote.clone(), r))),
            }
        }
        // Mismatched sides are never evaluated (see `Parsed::Mismatch`).
        _ => Outcome::Range,
    }
}

// ---- showing ---------------------------------------------------------------------------------------

/// How a side is written: `km`, `°C`, `USD`.
pub fn sym(side: &Side, english: bool) -> String {
    match side {
        Side::Unit(u) => (if english { u.sym.1 } else { u.sym.0 }).to_string(),
        Side::Money(c) => c.clone(),
    }
}

/// `v` rounded to `sig` significant digits.
fn round_sig(v: f64, sig: i32) -> f64 {
    if v == 0.0 || !v.is_finite() {
        return v;
    }
    let digits = sig - 1 - v.abs().log10().floor() as i32;
    if digits > 15 {
        v
    } else if digits >= 0 {
        let p = 10f64.powi(digits);
        (v * p).round() / p
    } else {
        let p = 10f64.powi(-digits);
        (v / p).round() * p
    }
}

/// A number of `side` as text: seven significant digits for a unit, two decimals for money (more
/// only for amounts below one cent). `comma`: decimal comma; `group`: thousands separators (off for
/// what is copied).
pub fn amount(v: f64, side: &Side, comma: bool, group: bool) -> String {
    match side {
        Side::Money(_) if v.abs() >= 0.01 => {
            let r = (v * 100.0).round() / 100.0;
            calc::format(if r == 0.0 { 0.0 } else { r }, comma, group)
        }
        _ => plain(v, comma, group),
    }
}

/// A number with seven significant digits (an exchange rate, a unit amount).
pub fn plain(v: f64, comma: bool, group: bool) -> String {
    let r = round_sig(v, 7);
    calc::format(if r == 0.0 { 0.0 } else { r }, comma, group)
}

/// What the result depends on, when it is not obvious: `(Indonesian, English)`.
pub fn note(from: &Side, to: &Side) -> Option<(&'static str, &'static str)> {
    let units: Vec<&Unit> = [from, to].iter().filter_map(|s| if let Side::Unit(u) = s { Some(*u) } else { None }).collect();
    let has = |sym: &str| units.iter().any(|u| u.sym.1 == sym);
    match units.first().map(|u| u.cat) {
        Some(Cat::Data) => Some(("1 KB = 1024 B", "1 KB = 1024 B")),
        Some(Cat::Time) if has("yr") => Some(("1 tahun = 365,25 hari", "1 year = 365.25 days")),
        Some(Cat::Time) if has("mo") => Some(("1 bulan = 30,44 hari", "1 month = 30.44 days")),
        Some(Cat::Volume) if has("gal") || has("pt") || has("qt") || has("cup") || has("fl oz") || has("tsp") || has("tbsp") => Some(("satuan US", "US units")),
        _ => None,
    }
}

/// A few units that can follow `from` (for the hint while the target is typed).
pub fn examples(from: &Side, english: bool) -> Vec<String> {
    match from {
        Side::Unit(u) => UNITS.iter().filter(|o| o.cat == u.cat && o.sym != u.sym).take(4).map(|o| sym(&Side::Unit(o), english)).collect(),
        Side::Money(c) => ["IDR", "USD", "EUR", "JPY"].iter().filter(|o| *o != c).take(3).map(|s| s.to_string()).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready(q: &str) -> (f64, Side, Side) {
        match parse(q) {
            Some(Parsed::Ready { value, from, to }) => (value, from, to),
            other => panic!("{q:?} should be a conversion, got {other:?}"),
        }
    }

    fn rates_off() -> Rates {
        Rates { on: false, base: "USD".into(), quote: "IDR".into(), value: None }
    }

    fn rates(value: Option<f64>) -> Rates {
        Rates { on: true, base: "USD".into(), quote: "IDR".into(), value }
    }

    /// Run a query end to end and give the number, with a 1e-9 relative tolerance in mind.
    fn number(q: &str) -> f64 {
        let (v, a, b) = ready(q);
        match evaluate(v, &a, &b, &rates_off()) {
            Outcome::Value { number, .. } => number,
            other => panic!("{q:?}: {other:?}"),
        }
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() <= 1e-9 * b.abs().max(1.0)
    }

    fn text(q: &str, comma: bool) -> String {
        let (v, a, b) = ready(q);
        match evaluate(v, &a, &b, &rates_off()) {
            Outcome::Value { number, .. } => format!("{} {}", amount(number, &b, comma, true), sym(&b, !comma)),
            other => panic!("{q:?}: {other:?}"),
        }
    }

    // ---- the examples of the brief -------------------------------------------------------------

    #[test]
    fn the_examples_of_the_brief() {
        assert_eq!(text("10 km ke mil", true), "6,213712 mil", "10 km in miles");
        assert_eq!(text("5 kg in lb", false), "11.02311 lb");
        assert_eq!(text("30 c ke f", true), "86 °F");
        assert_eq!(text("1,5 jam ke menit", true), "90 menit", "a decimal comma");
        assert_eq!(text("1.5 h to min", false), "90 min", "a decimal point, English words");
        let (v, a, b) = ready("100 usd ke idr");
        assert_eq!((v, a, b), (100.0, Side::Money("USD".into()), Side::Money("IDR".into())));
    }

    #[test]
    fn length() {
        assert!(close(number("1 km ke m"), 1000.0));
        assert!(close(number("1 mil ke km"), 1.609344));
        assert!(close(number("12 in ke cm"), 30.48));
        assert!(close(number("6 ft ke m"), 1.8288));
        assert!(close(number("100 yd ke m"), 91.44));
        assert!(close(number("2,5 kaki ke inci"), 30.0));
        assert!(close(number("250 mm ke cm"), 25.0));
        assert!(close(number("1 mile to km"), 1.609344));
    }

    #[test]
    fn mass() {
        assert!(close(number("1 kg ke g"), 1000.0));
        assert!(close(number("1 ons ke g"), 100.0), "the Indonesian ons is 100 g");
        assert!(close(number("2 kuintal ke kg"), 200.0));
        assert!(close(number("1 ton ke kg"), 1000.0));
        assert!(close(number("1 lb ke g"), 453.59237));
        assert!(close(number("16 oz ke lb"), 1.0), "16 oz is a pound");
        assert!(close(number("500 mg ke g"), 0.5));
        assert!(close(number("1 kilo ke ons"), 10.0));
    }

    #[test]
    fn temperature() {
        assert!(close(number("0 c ke f"), 32.0));
        assert!(close(number("100 c ke f"), 212.0));
        assert!(close(number("98,6 f ke c"), 37.0));
        assert!(close(number("0 c ke k"), 273.15));
        assert!(close(number("300 k ke c"), 26.85));
        assert!(close(number("-40 c ke f"), -40.0));
        assert!(close(number("-40 f ke c"), -40.0));
        assert!(close(number("30°c to °f"), 86.0), "the degree sign, glued to the number");
        assert!(close(number("30 celsius ke fahrenheit"), 86.0));
    }

    #[test]
    fn volume() {
        assert!(close(number("1 l ke ml"), 1000.0));
        assert!(close(number("1 gal ke l"), 3.785411784));
        assert!(close(number("2 sdm ke ml"), 2.0 * 14.78676478125));
        assert!(close(number("1 sdt ke ml"), 4.92892159375));
        assert!(close(number("1 cup ke ml"), 236.5882365));
        assert!(close(number("1 m3 ke l"), 1000.0));
        assert!(close(number("500 cc ke l"), 0.5));
        assert!(close(number("8 fl oz ke ml"), 8.0 * 29.5735295625), "two words that are one unit");
        assert!(close(number("8 oz ke ml"), 8.0 * 29.5735295625), "oz next to a volume is a fluid ounce");
        assert!(close(number("1 qt ke pt"), 2.0));
    }

    #[test]
    fn time() {
        assert!(close(number("2 jam ke menit"), 120.0));
        assert!(close(number("90 menit ke jam"), 1.5));
        assert!(close(number("1 hari ke jam"), 24.0));
        assert!(close(number("1 minggu ke hari"), 7.0));
        assert!(close(number("1 tahun ke hari"), 365.25));
        assert!(close(number("1 bulan ke hari"), 30.4375));
        assert!(close(number("1500 ms ke s"), 1.5));
        assert!(close(number("1 h to s"), 3600.0));
        assert!(close(number("2 weeks to days"), 14.0));
    }

    #[test]
    fn data_size_counts_in_1024s_like_windows() {
        assert!(close(number("1 gb ke mb"), 1024.0));
        assert!(close(number("2048 kb ke mb"), 2.0));
        assert!(close(number("1 tb ke gb"), 1024.0));
        assert!(close(number("1 kb ke byte"), 1024.0));
        assert!(close(number("1 byte ke bit"), 8.0));
        assert!(close(number("1,5 GB to MB"), 1536.0));
        assert!(close(number("1 gib to mib"), 1024.0), "the binary names mean the same here");
    }

    #[test]
    fn the_category_comes_from_the_pair() {
        // `m`: meter next to a length, minute next to a time.
        assert!(close(number("500 m ke km"), 0.5));
        assert!(close(number("90 m ke jam"), 1.5));
        assert!(close(number("120 menit ke m"), 120.0 * 60.0 / 60.0));
        assert!(close(number("5 km ke m"), 5000.0));
        // `oz`: mass or fluid ounce.
        assert!(close(number("2 oz ke g"), 56.69904625));
        assert!(close(number("2 oz ke ml"), 59.147059125));
        // `in` is an inch AND a connector.
        assert!(close(number("5 in in cm"), 12.7));
        assert!(close(number("5 cm in in"), 5.0 / 2.54));
        assert!(close(number("5 in to cm"), 12.7));
        // `mil` is a mile, `ons` is 100 g and not an ounce.
        assert!(close(number("1 mil ke m"), 1609.344));
    }

    // ---- how the query is read -------------------------------------------------------------------

    #[test]
    fn the_connector_the_spacing_and_the_case_are_free() {
        for q in ["10 km ke mil", "10 KM KE MIL", "10km ke mil", "10 km to mi", "10 km in mi", "10 km into mi", "10 km jadi mil", "10 km menjadi mil", "10 km dalam mil", "10 km = mil", "10 km → mil", "10 km -> mi", "  10   km   ke   mil  ", "10 Kilometer ke Mile"] {
            let (v, a, b) = ready(q);
            assert!(close(v, 10.0), "{q}");
            assert_eq!((sym(&a, true), sym(&b, true)), ("km".to_string(), "mi".to_string()), "{q}");
        }
    }

    #[test]
    fn numbers_with_commas_points_signs_and_groups() {
        let v = |q: &str| ready(q).0;
        assert_eq!(v("1,5 jam ke menit"), 1.5);
        assert_eq!(v("1.5 jam ke menit"), 1.5);
        assert_eq!(v(",5 jam ke menit"), 0.5);
        assert_eq!(v(".5 jam ke menit"), 0.5);
        assert_eq!(v("-5 c ke f"), -5.0);
        assert_eq!(v("−5 c ke f"), -5.0, "a typographic minus");
        assert_eq!(v("+5 c ke f"), 5.0);
        assert_eq!(v("1.000.000 m ke km"), 1_000_000.0, "thousands, Indonesian");
        assert_eq!(v("1,000,000 m ke km"), 1_000_000.0, "thousands, English");
        assert_eq!(v("1.234,56 m ke km"), 1234.56);
        assert_eq!(v("1,234.56 m ke km"), 1234.56);
        assert_eq!(v("12.345.678,9 m ke km"), 12_345_678.9);
        // One separator is the decimal one, as in the calculator: there is no guessing about "1.000".
        assert_eq!(v("1.000 m ke km"), 1.0);
        // Not numbers: groups that are not groups of three, or mixed in a strange order.
        for bad in ["1.00.000 m ke km", "1,2.3,4 m ke km", "1..5 m ke km", "..5 m ke km", "12.3456.789 m ke km", "e5 m ke km"] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_currency_symbol_in_front_is_the_source_currency() {
        let (v, a, b) = ready("$100 ke idr");
        assert_eq!((v, a, b), (100.0, Side::Money("USD".into()), Side::Money("IDR".into())));
        let (v, a, b) = ready("Rp 50.000 to usd");
        assert_eq!((v, a, b), (50_000.0, Side::Money("IDR".into()), Side::Money("USD".into())));
        let (v, a, _) = ready("rp50000 ke eur");
        assert_eq!((v, a), (50_000.0, Side::Money("IDR".into())));
        assert_eq!(ready("€5 to usd").1, Side::Money("EUR".into()));
        assert_eq!(ready("Rp. 1.500 ke usd").0, 1500.0);
        // Words are not symbols.
        assert_eq!(parse("rpm 5 ke idr"), None);
        assert_eq!(parse("5 rpm ke idr"), None);
    }

    #[test]
    fn currency_codes_and_words() {
        for (q, from, to) in [("100 usd ke idr", "USD", "IDR"), ("100 USD to Idr", "USD", "IDR"), ("5 euro ke rupiah", "EUR", "IDR"), ("5 dolar ke yen", "USD", "JPY"), ("1,5 ringgit ke sgd", "MYR", "SGD"), ("20 gbp in eur", "GBP", "EUR")] {
            let (_, a, b) = ready(q);
            assert_eq!((a, b), (Side::Money(from.into()), Side::Money(to.into())), "{q}");
        }
    }

    #[test]
    fn a_target_that_is_still_to_be_typed_gets_a_hint() {
        match parse("10 km ke").unwrap() {
            Parsed::NeedTarget { value, from } => {
                assert_eq!(value, 10.0);
                assert_eq!(sym(&from, false), "km");
                assert_eq!(examples(&from, false), ["mm", "cm", "m", "inci"]);
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(parse("10 km to"), Some(Parsed::NeedTarget { .. })));
        assert!(matches!(parse("$5 ke"), Some(Parsed::NeedTarget { from: Side::Money(_), .. })));
        // But a bare "10 km" stays a search: an app may be called that.
        assert_eq!(parse("10 km"), None);
        assert_eq!(parse("10"), None);
        // An unknown target is not a conversion either.
        assert_eq!(parse("10 km ke foobar"), None);
    }

    #[test]
    fn different_kinds_of_measure_do_not_convert() {
        match parse("10 km ke kg").unwrap() {
            Parsed::Mismatch { from, to } => assert_eq!((sym(&from, false), sym(&to, false)), ("km".to_string(), "kg".to_string())),
            other => panic!("{other:?}"),
        }
        assert!(matches!(parse("5 usd ke kg"), Some(Parsed::Mismatch { .. })), "money and a unit");
        assert!(matches!(parse("5 c ke m"), Some(Parsed::Mismatch { .. })), "a temperature and a length");
    }

    /// The conversion must not steal what other commands or an app search mean.
    #[test]
    fn ordinary_searches_stay_searches() {
        for q in ["vlc", "3d builder", "2 in 1 laptop", "7 zip", "1 to 1", "ke mil", "km ke mil", "notepad in", "10 apples ke kg", "to do list", "10 ke 20", "chrome to", "5 + 5 km", "visual studio 2022"] {
            assert_eq!(parse(q), None, "{q}");
        }
        // A sum is the calculator's, never a conversion (checked first in `command::parse`; here the
        // units are missing anyway).
        assert_eq!(parse("12*3"), None);
        assert_eq!(parse("2x3"), None);
    }

    #[test]
    fn every_unit_name_is_known_once_per_category() {
        for (i, u) in UNITS.iter().enumerate() {
            assert!(!u.names.is_empty() && u.per > 0.0, "{:?}", u.sym);
            for n in u.names {
                assert_eq!(*n, fold(n).replace([' ', '.'], ""), "names are typed the way they are matched: {n}");
                // No other unit of the same category may answer to the same name.
                for (j, o) in UNITS.iter().enumerate() {
                    assert!(i == j || o.cat != u.cat || !o.names.contains(n), "{n} is ambiguous inside {:?}", u.cat);
                }
            }
        }
        // No unit name is a currency code (a code would then be two things at once).
        for u in UNITS {
            for n in u.names {
                assert!(!CURRENCIES.contains(&n.to_ascii_uppercase().as_str()), "{n} is a unit and a currency");
            }
        }
        // And nothing is both a connector and a unit except the inch.
        for c in CONNECTORS {
            let units: Vec<_> = UNITS.iter().filter(|u| u.names.contains(c)).collect();
            assert!(units.is_empty() || *c == "in", "{c}");
        }
    }

    // ---- currency --------------------------------------------------------------------------------

    fn eval_money(q: &str, r: &Rates) -> Outcome {
        let (v, a, b) = ready(q);
        evaluate(v, &a, &b, r)
    }

    #[test]
    fn the_known_pair_converts_both_ways() {
        let r = rates(Some(18_229.0));
        match eval_money("100 usd ke idr", &r) {
            Outcome::Value { number, rate } => {
                assert!(close(number, 1_822_900.0));
                assert_eq!(rate, Some(("USD".into(), "IDR".into(), 18_229.0)));
            }
            other => panic!("{other:?}"),
        }
        match eval_money("1.822.900 idr ke usd", &r) {
            Outcome::Value { number, .. } => assert!(close(number, 100.0), "{number}"),
            other => panic!("{other:?}"),
        }
        match eval_money("50 usd ke usd", &r) {
            Outcome::Value { number, rate } => assert_eq!((number, rate), (50.0, None), "the same currency needs no rate"),
            other => panic!("{other:?}"),
        }
        // Even with the chip off, converting a currency to itself is a plain number.
        assert!(matches!(eval_money("50 usd ke usd", &rates_off()), Outcome::Value { .. }));
    }

    #[test]
    fn without_a_rate_the_row_says_why_and_never_guesses() {
        assert_eq!(eval_money("100 usd ke idr", &rates_off()), Outcome::NoRate(Why::Off), "the chip is off: no request is ever made");
        let waiting = Outcome::NoRate(Why::Waiting { base: "USD".into(), quote: "IDR".into() });
        assert_eq!(eval_money("100 usd ke idr", &rates(None)), waiting, "on, but nothing fetched yet");
        assert_eq!(eval_money("100 idr ke usd", &rates(None)), waiting);
        // A bad rate is no rate.
        for bad in [0.0, -3.0, f64::NAN, f64::INFINITY] {
            assert_eq!(eval_money("100 usd ke idr", &rates(Some(bad))), waiting, "{bad}");
        }
        // Another pair: Moku only has USD/IDR.
        let other = Outcome::NoRate(Why::OtherPair { base: "USD".into(), quote: "IDR".into() });
        assert_eq!(eval_money("100 eur ke usd", &rates(Some(18_229.0))), other);
        assert_eq!(eval_money("100 usd ke eur", &rates(Some(18_229.0))), other);
        assert_eq!(eval_money("100 eur ke idr", &rates(Some(18_229.0))), other, "no cross rates are made up");
    }

    #[test]
    fn a_configured_pair_other_than_the_default_is_the_known_one() {
        let eur_usd = Rates { on: true, base: "EUR".into(), quote: "USD".into(), value: Some(1.08) };
        match eval_money("10 eur ke usd", &eur_usd) {
            Outcome::Value { number, .. } => assert!(close(number, 10.8)),
            other => panic!("{other:?}"),
        }
        assert!(matches!(eval_money("10 usd ke idr", &eur_usd), Outcome::NoRate(Why::OtherPair { .. })));
    }

    #[test]
    fn a_result_that_is_too_big_is_a_range_error() {
        // 300 nines is a finite number, but 1e300 petabytes in bits is not.
        let big = "9".repeat(300);
        let (v, a, b) = ready(&format!("{big} pb ke bit"));
        assert!(v.is_finite());
        assert_eq!(evaluate(v, &a, &b, &rates_off()), Outcome::Range);
        // 400 nines does not fit a number at all: not a conversion.
        assert_eq!(parse(&format!("{} pb ke bit", "9".repeat(400))), None);
    }

    #[test]
    fn rupiah_are_written_with_a_point_for_thousands() {
        assert_eq!(ready("Rp 50.000 to usd").0, 50_000.0);
        assert_eq!(ready("50.000 idr ke usd").0, 50_000.0);
        assert_eq!(ready("1.500 rupiah ke usd").0, 1500.0);
        assert_eq!(ready("-2.500 idr ke usd").0, -2500.0);
        // Everything else keeps the single separator as the decimal one.
        assert_eq!(ready("1.500 usd ke idr").0, 1.5);
        assert_eq!(ready("1.5 idr ke usd").0, 1.5);
        assert_eq!(ready("1.500 m ke km").0, 1.5);
    }

    // ---- showing ---------------------------------------------------------------------------------

    #[test]
    fn amounts_are_rounded_for_reading() {
        let km = Side::Unit(&UNITS[3]);
        assert_eq!(amount(6.2137119223733395, &km, true, true), "6,213712");
        assert_eq!(amount(6.2137119223733395, &km, false, true), "6.213712");
        assert_eq!(amount(1234567.891, &km, true, true), "1.234.568", "seven significant digits");
        assert_eq!(amount(1234567.891, &km, true, false), "1234568", "copied without grouping");
        assert_eq!(amount(0.000123456789, &km, true, true), "0,0001234568");
        assert_eq!(amount(86.00000000000001, &km, true, true), "86", "float noise is gone");
        assert_eq!(amount(-0.0, &km, true, true), "0");
        let idr = Side::Money("IDR".into());
        assert_eq!(amount(1_822_900.0, &idr, true, true), "1.822.900");
        assert_eq!(amount(1_822_900.456, &idr, false, true), "1,822,900.46", "money: two decimals");
        assert_eq!(amount(55.3649, &Side::Money("USD".into()), true, true), "55,36");
        assert_eq!(amount(0.004321, &Side::Money("USD".into()), false, true), "0.004321", "below a cent: significant digits");
    }

    #[test]
    fn the_result_row_names_its_assumptions() {
        let unit = |sym: &str| Side::Unit(UNITS.iter().find(|u| u.sym.1 == sym).unwrap());
        assert_eq!(note(&unit("GB"), &unit("MB")).unwrap().1, "1 KB = 1024 B");
        assert_eq!(note(&unit("yr"), &unit("day")).unwrap().1, "1 year = 365.25 days");
        assert_eq!(note(&unit("mo"), &unit("day")).unwrap().1, "1 month = 30.44 days");
        assert_eq!(note(&unit("L"), &unit("gal")).unwrap().1, "US units");
        assert_eq!(note(&unit("km"), &unit("mi")), None);
        assert_eq!(note(&unit("h"), &unit("min")), None);
        assert_eq!(note(&Side::Money("USD".into()), &Side::Money("IDR".into())), None);
    }

    #[test]
    fn the_symbols_follow_the_language() {
        let (_, a, b) = ready("1,5 jam ke menit");
        assert_eq!((sym(&a, false), sym(&b, false)), ("jam".to_string(), "menit".to_string()));
        assert_eq!((sym(&a, true), sym(&b, true)), ("h".to_string(), "min".to_string()));
        assert_eq!(sym(&Side::Money("USD".into()), false), "USD");
    }

    #[test]
    fn nothing_is_evaluated_for_mismatched_sides() {
        let Some(Parsed::Mismatch { from, to }) = parse("10 km ke kg") else { panic!() };
        assert_eq!(evaluate(10.0, &from, &to, &rates(Some(1.0))), Outcome::Range);
    }
}
