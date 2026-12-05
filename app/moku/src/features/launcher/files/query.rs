//! The pure half of the launcher's file search: what the typed text means as words, the Windows
//! Search SQL for them, how the rows the index returns become [`Hit`]s, and how those are ranked,
//! de-duplicated, filtered and shown. No Windows API in here, so all of it is unit-tested.
//!
//! # User text never changes the query's structure
//!
//! The SQL is not "escaped"; it is *built from a whitelist*. The typed text is cut into words at
//! every character that is not a letter or a digit ([`terms`]), so the only things that ever reach
//! the SQL are alphanumeric words, each placed inside a quoted literal of a fixed template
//! (`CONTAINS(System.FileName, '"word*"')`, `LIKE '%-word%'`). A quote, a `%` or `_` wildcard, a
//! `*`, a bracket, a backslash, a NUL or `--` cannot get through because none of them is a letter
//! or a digit; the tests feed the builders hostile text and check that, with every literal blanked
//! out, the statement is always the same skeleton for the same number of words.
//!
//! # What matches
//!
//! The index is asked the way Explorer's own search box asks it: a name matches when a *word* of
//! it starts with each typed word (`"rep*"` finds `Monthly report.pdf` and `my_report_2.docx`).
//! That is the Spotlight rule too, and it is the cheap one: a full-text prefix lookup takes about
//! 30 ms on a large index, where `LIKE '%rep%'` (a substring scan) takes 100 ms to 850 ms.
//! The one gap of the full-text word breaker is hyphen-joined names (`Laporan-Keuangan.xlsx`: the
//! word `keuangan` is not a word of its own to the index), so a second, slower pass
//! ([`joined_step`]) adds those when the first one has already been answered.

use super::super::matcher::{Prepared, fold, score};

/// Most rows shown under the apps.
pub const MAX_FILES: usize = 8;
/// Words of the typed text that are used; the rest is ignored.
pub const MAX_TERMS: usize = 5;
/// Longest word that is used (letters).
pub const MAX_TERM_CHARS: usize = 40;
/// A search starts when the longest word has at least this many letters (one letter matches half the disk).
pub const MIN_TERM_CHARS: usize = 2;
/// The hyphen pass only runs for words of at least this many letters: it is a substring scan.
pub const JOINED_MIN_CHARS: usize = 3;
/// Rows asked of the index per query (a few times what is shown: they are ranked again here).
pub const FAST_ROWS: usize = 48;
pub const FOLDER_ROWS: usize = 12;
pub const JOINED_ROWS: usize = 24;
/// At least this many file rows stay on the first screen of the list when there are any (see [`compose`]).
pub const MIN_FILE_ROWS: usize = 2;

// ---- words ---------------------------------------------------------------------------------------

/// The words of `input`: lower case, only letters and digits, cut at everything else, at most
/// [`MAX_TERMS`] distinct words of at most [`MAX_TERM_CHARS`] characters.
pub fn terms(input: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for word in input.split(|c: char| !c.is_alphanumeric()) {
        // Lower-casing can add a combining mark (İ → i + U+0307): only letters and digits stay.
        let w: String = word.chars().flat_map(char::to_lowercase).filter(|c| c.is_alphanumeric()).take(MAX_TERM_CHARS).collect();
        if !w.is_empty() && !out.contains(&w) {
            out.push(w);
        }
        if out.len() == MAX_TERMS {
            break;
        }
    }
    out
}

/// The normalised search words (`"Laporan  keuangan!"` → `"laporan keuangan"`), or `None` when
/// there is nothing worth asking the index for. Two typed texts with the same key give the same
/// results, so the key is what the debounce, the cache and the request ids are about.
pub fn key(input: &str) -> Option<String> {
    let t = terms(input);
    t.iter().any(|w| w.chars().count() >= MIN_TERM_CHARS).then(|| t.join(" "))
}

// ---- SQL -----------------------------------------------------------------------------------------

/// One query for the index and how many of its rows to read.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub sql: String,
    pub rows: usize,
}

/// Words of a path that mark a dependency or cache folder nobody looks into by name. Their
/// folders hold thousands of files each on a developer's PC, and the words of a path are
/// full-text indexed, so one `NOT CONTAINS` drops them in the index at no real cost. (More
/// folders of this kind are dropped or demoted in [`rank`].)
const JUNK_WORDS: &str = "\"node_modules\" OR \"site-packages\" OR \"__pycache__\"";

fn select(top: usize) -> String {
    format!("SELECT TOP {top} System.ItemUrl, System.ItemType, System.DateModified FROM SystemIndex WHERE SCOPE='file:' AND NOT CONTAINS(System.ItemPathDisplay, '{JUNK_WORDS}')")
}

/// The words as they may appear in SQL: letters and digits only, again (the one place that
/// decides what reaches a statement, whatever the caller passed).
fn clean(input: &str) -> Vec<String> {
    key(input).map(|k| k.split(' ').map(|w| w.chars().filter(|c| c.is_alphanumeric()).collect::<String>()).filter(|w| !w.is_empty()).collect()).unwrap_or_default()
}

/// The quick pass: names with a word that starts with each typed word, through the full-text
/// index. Two queries: files and folders by relevance, then folders alone (they rank lower and
/// would not make the first rows otherwise).
pub fn fast_steps(input: &str) -> Vec<Step> {
    let words = clean(input);
    if words.is_empty() {
        return vec![];
    }
    let preds: String = words.iter().map(|w| format!(" AND CONTAINS(System.FileName, '\"{w}*\"')")).collect();
    vec![
        Step { sql: format!("{}{preds} ORDER BY System.Search.Rank DESC", select(FAST_ROWS)), rows: FAST_ROWS },
        Step { sql: format!("{}{preds} AND System.ItemType = 'Directory' ORDER BY System.Search.Rank DESC", select(FOLDER_ROWS)), rows: FOLDER_ROWS },
    ]
}

/// Can this word be looked for after a hyphen? It takes [`JOINED_MIN_CHARS`] letters or more, and
/// only letters: the provider's substring scan costs about 150 ms for such a word, but a word with
/// a digit in it makes the same scan take 1.6 s on a large index (measured), which would hold up
/// the next keystroke's query.
fn can_follow_hyphen(w: &str) -> bool {
    w.chars().count() >= JOINED_MIN_CHARS && w.chars().all(char::is_alphabetic)
}

/// The slow pass: the same words, but a word may also follow a hyphen (`LIKE '%-word%'`), which the
/// index's word breaker does not split at. A substring scan (see [`can_follow_hyphen`] for which
/// words it is used for; the others stay full-text prefix words), newest first. `None` when no
/// word qualifies.
pub fn joined_step(input: &str) -> Option<Step> {
    let words = clean(input);
    if !words.iter().any(|w| can_follow_hyphen(w)) {
        return None;
    }
    let preds: String = words
        .iter()
        .map(|w| if can_follow_hyphen(w) { format!(" AND (CONTAINS(System.FileName, '\"{w}*\"') OR System.FileName LIKE '%-{w}%')") } else { format!(" AND CONTAINS(System.FileName, '\"{w}*\"')") })
        .collect();
    Some(Step { sql: format!("{}{preds} ORDER BY System.DateModified DESC", select(JOINED_ROWS)), rows: JOINED_ROWS })
}

// ---- rows → hits ---------------------------------------------------------------------------------

/// A file or folder the index found.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    /// Full path, backslashes.
    pub path: String,
    /// Last component.
    pub name: String,
    pub folder: bool,
    /// Unix seconds, 0 = unknown.
    pub modified: i64,
    /// Where the index put it (0 = first): its own relevance, a small part of the ranking.
    pub order: usize,
}

/// `file:C:/Users/x/a b.txt` → `C:\Users\x\a b.txt`; `file://server/share/a` → `\\server\share\a`.
/// `None` for anything that is not an absolute path.
pub fn path_from_url(url: &str) -> Option<String> {
    let rest = url.get(..5).filter(|p| p.eq_ignore_ascii_case("file:")).map(|_| &url[5..])?;
    let slashes = rest.chars().take_while(|c| *c == '/' || *c == '\\').count();
    let body = &rest[slashes..];
    let drive = body.as_bytes().get(1) == Some(&b':') && body.as_bytes().first().is_some_and(u8::is_ascii_alphabetic);
    let path = match (drive, slashes) {
        (true, _) => body.replace('/', "\\"),
        (false, 2) => format!("\\\\{}", body.replace('/', "\\")),
        _ => return None,
    };
    let bad = path.chars().any(|c| c.is_control() || c == '"');
    (!bad && path.len() > 3).then_some(path)
}

/// Directories whose contents are never shown: dependency and version-control stores, caches,
/// the recycle bin. Compared with each folder of the path, lower case.
const HIDDEN_DIRS: &[&str] = &["node_modules", "site-packages", "__pycache__", ".git", ".svn", ".hg", "$recycle.bin", ".gradle", ".m2", ".nuget", ".npm", ".venv", ".rustup", ".cache"];
/// Directories whose contents are build output, app data or system files: shown only when
/// nothing better matches (a heavy penalty in [`rank`]).
const DEMOTED_DIRS: &[&str] = &["target", "build", "dist", "obj", "out", ".build", ".next", ".nuxt", "bin", "appdata", "programdata", "windows", "program files", "program files (x86)", "vendor", ".vs", ".idea", "temp", "tmp"];
/// Kinds of item that are not files or folders to the user (saved searches, libraries).
const HIDDEN_KINDS: &[&str] = &[".search-ms", ".searchconnector-ms", ".library-ms"];

/// The folders above the last component, lower case.
fn parents(path: &str) -> impl Iterator<Item = String> + '_ {
    let mut parts: Vec<&str> = path.trim_end_matches('\\').split('\\').collect();
    parts.pop();
    parts.into_iter().map(str::to_lowercase)
}

fn is_hidden(path: &str, folder: bool, kind: &str) -> bool {
    if HIDDEN_KINDS.iter().any(|k| kind.eq_ignore_ascii_case(k)) {
        return true;
    }
    let lower = path.to_lowercase();
    // Start Menu shortcuts are the app list's job: a second row for the same program is noise.
    if !folder && lower.ends_with(".lnk") && lower.contains("\\start menu\\") {
        return true;
    }
    let last = lower.trim_end_matches('\\').rsplit('\\').next().unwrap_or("");
    parents(path).any(|p| HIDDEN_DIRS.contains(&p.as_str())) || (folder && HIDDEN_DIRS.contains(&last))
}

fn is_demoted(path: &str) -> bool {
    parents(path).any(|p| DEMOTED_DIRS.contains(&p.as_str()))
}

/// A row of the index as a hit, or `None` when it is not something to show.
pub fn hit_from_row(url: &str, kind: &str, modified: i64, order: usize) -> Option<Hit> {
    let path = path_from_url(url)?;
    let folder = kind.eq_ignore_ascii_case("Directory");
    if is_hidden(&path, folder, kind) {
        return None;
    }
    let name = path.trim_end_matches('\\').rsplit('\\').next().unwrap_or("").to_string();
    (!name.is_empty()).then_some(Hit { path: path.trim_end_matches('\\').to_string(), name, folder, modified, order })
}

// ---- ranking -------------------------------------------------------------------------------------

/// Score of a name for a query whose words are `fq` (folded, joined by spaces). Judged on the
/// name without its extension first ("report" is the name of `report.pdf`), then on the whole name.
fn name_score(fq: &str, name: &str, folder: bool) -> i32 {
    const NO_TIER: i32 = 500;
    let stem = if folder { name } else { name.rsplit_once('.').filter(|(s, _)| !s.is_empty()).map_or(name, |(s, _)| s) };
    let by_stem = score(fq, &Prepared::new(stem)).map(|(_, s)| s);
    let by_name = score(fq, &Prepared::new(name)).map(|(_, s)| s - 80);
    // The index matched it, so it is relevant even when the order of the words differs from the typed one.
    by_stem.into_iter().chain(by_name).max().unwrap_or(NO_TIER)
}

fn recency_bonus(modified: i64, now: i64) -> i32 {
    if modified <= 0 {
        return 0;
    }
    match (now - modified).max(0) / 86_400 {
        0 => 40,
        1..=6 => 30,
        7..=29 => 20,
        30..=179 => 10,
        _ => 0,
    }
}

/// De-duplicate (by path, the first one wins), rank and cut to [`MAX_FILES`]. Best name match
/// first; folders, recent items and the index's own order break ties; build and system folders
/// sink. `now` is Unix seconds.
pub fn rank(hits: Vec<Hit>, input: &str, now: i64) -> Vec<Hit> {
    let fq = fold(&terms(input).join(" "));
    let mut seen = std::collections::HashSet::new();
    let mut scored: Vec<(i32, Hit)> = hits
        .into_iter()
        .filter(|h| seen.insert(h.path.to_lowercase()))
        .map(|h| {
            let s = name_score(&fq, &h.name, h.folder) + if h.folder { 20 } else { 0 } + recency_bonus(h.modified, now) + 24i32.saturating_sub(h.order.min(24) as i32) - if is_demoted(&h.path) { 250 } else { 0 };
            (s, h)
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.modified.cmp(&a.1.modified)).then_with(|| a.1.name.to_lowercase().cmp(&b.1.name.to_lowercase())).then_with(|| a.1.path.cmp(&b.1.path)));
    scored.into_iter().take(MAX_FILES).map(|(_, h)| h).collect()
}

/// The rows of an earlier, shorter or different query that still match `input`: a name that has
/// every typed word in it. Shown while the new answer is on its way, so the list does not blink
/// empty at each key; a row that does not match what is typed now is never shown (or opened).
pub fn refine<'a>(hits: &'a [Hit], input: &str) -> Vec<&'a Hit> {
    let words: Vec<String> = terms(input).iter().map(|w| fold(w)).collect();
    if words.is_empty() {
        return vec![];
    }
    hits.iter().filter(|h| {
        let name = fold(&h.name);
        words.iter().all(|w| name.contains(w.as_str()))
    }).collect()
}

/// Put the file rows under the app rows. When there are file rows, the apps give up room so that
/// at least [`MIN_FILE_ROWS`] of the files are on the first `screen` rows. Generic so the
/// launcher's `Item` stays out of this module.
pub fn compose<T>(mut apps: Vec<T>, files: Vec<T>, screen: usize) -> Vec<T> {
    let keep = screen.saturating_sub(files.len().min(MIN_FILE_ROWS));
    if !files.is_empty() {
        apps.truncate(keep);
    }
    apps.extend(files);
    apps
}

// ---- showing a hit -------------------------------------------------------------------------------

/// The folder a hit is in.
pub fn parent_of(path: &str) -> &str {
    let p = path.trim_end_matches('\\');
    match p.rfind('\\') {
        Some(0) | None => p,
        // `C:\x` → `C:\`
        Some(i) if p[..i].ends_with(':') => &p[..=i],
        Some(i) => &p[..i],
    }
}

/// `folder` shortened to at most `max` characters from the middle (`C:\Users\…\Reports\2026`):
/// the drive and the innermost folders are what tell places apart.
pub fn display_folder(folder: &str, max: usize) -> String {
    if folder.chars().count() <= max {
        return folder.to_string();
    }
    let parts: Vec<&str> = folder.trim_end_matches('\\').split('\\').collect();
    let head = parts[0];
    let mut tail: Vec<&str> = vec![];
    let mut used = head.chars().count() + 3; // "\…\"
    for p in parts.iter().skip(1).rev() {
        let n = p.chars().count() + 1;
        if used + n > max && !tail.is_empty() {
            break;
        }
        tail.push(p);
        used += n;
    }
    tail.reverse();
    let tail = tail.join("\\");
    let s = format!("{head}\\…\\{tail}");
    if s.chars().count() <= max { s } else { format!("…{}", s.chars().skip(s.chars().count() - (max - 1)).collect::<String>()) }
}

/// Extensions whose icon differs from file to file (the program's or picture's own): each file
/// gets its own icon. Every other extension shares one icon, so one helper run serves all of them.
const OWN_ICON: &[&str] = &["exe", "lnk", "ico", "cur", "ani", "scr", "msi", "url", "appref-ms", "cpl", "dll", "msc", "theme"];

/// The icon-cache key of a file hit: the extension for most files (`ext:.pdf`), the path for the
/// ones with an icon of their own.
pub fn icon_key(path: &str) -> String {
    let name = path.rsplit('\\').next().unwrap_or(path);
    match name.rsplit_once('.').filter(|(s, _)| !s.is_empty()).map(|(_, e)| e.to_lowercase()) {
        Some(e) if !OWN_ICON.contains(&e.as_str()) && e.len() <= 12 && e.chars().all(|c| c.is_ascii_alphanumeric()) => format!("ext:.{e}"),
        Some(_) => format!("path:{}", path.to_lowercase()),
        None => "ext:".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(path: &str, folder: bool, modified: i64, order: usize) -> Hit {
        Hit { path: path.into(), name: path.rsplit('\\').next().unwrap().into(), folder, modified, order }
    }

    // ---- words and keys --------------------------------------------------------------------

    #[test]
    fn the_typed_text_becomes_lower_case_words_of_letters_and_digits() {
        assert_eq!(terms("Laporan  Keuangan!"), ["laporan", "keuangan"]);
        assert_eq!(terms("my_report-2026.final.pdf"), ["my", "report", "2026", "final", "pdf"]);
        assert_eq!(terms("  "), Vec::<String>::new());
        assert_eq!(terms("rep rep REP"), ["rep"], "a repeated word is asked once");
        assert_eq!(terms("a b c d e f g"), ["a", "b", "c", "d", "e"], "at most five words");
        assert_eq!(terms(&"x".repeat(500))[0].chars().count(), MAX_TERM_CHARS);
        assert_eq!(terms("Çalışma Ünite 名前"), ["çalışma", "ünite", "名前"], "other alphabets are words too");
        assert_eq!(terms("İstanbul"), ["istanbul"], "the combining dot that lower-casing adds is dropped");
    }

    #[test]
    fn a_search_needs_a_word_of_two_letters() {
        assert_eq!(key("r"), None);
        assert_eq!(key("r a"), None, "two one-letter words are still too broad");
        assert_eq!(key("   "), None);
        assert_eq!(key("--"), None);
        assert_eq!(key("re"), Some("re".into()));
        assert_eq!(key("a re"), Some("a re".into()));
        assert_eq!(key("Laporan   KEUANGAN."), Some("laporan keuangan".into()), "the key is what the results depend on");
        assert_eq!(key("laporan keuangan"), key("Laporan  keuangan "));
    }

    // ---- SQL: structure and escaping -------------------------------------------------------

    /// The statement with every string literal blanked out: what is left is its structure.
    fn skeleton(sql: &str) -> String {
        let mut out = String::new();
        let mut chars = sql.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '\'' {
                out.push(c);
                continue;
            }
            loop {
                match chars.next() {
                    Some('\'') if chars.peek() == Some(&'\'') => {
                        chars.next();
                    }
                    Some('\'') => break,
                    Some(_) => {}
                    None => panic!("a string literal is never closed in: {sql}"),
                }
            }
            out.push('?');
        }
        out
    }

    /// The contents of the string literals, in order.
    fn literals(sql: &str) -> Vec<String> {
        let mut out = vec![];
        let mut chars = sql.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '\'' {
                continue;
            }
            let mut lit = String::new();
            loop {
                match chars.next() {
                    Some('\'') if chars.peek() == Some(&'\'') => {
                        chars.next();
                        lit.push('\'');
                    }
                    Some('\'') | None => break,
                    Some(c) => lit.push(c),
                }
            }
            out.push(lit);
        }
        out
    }

    const HOSTILE: &[&str] = &[
        "foo'; DROP TABLE SystemIndex; --",
        "' OR 1=1 --",
        "x') OR (System.FileName LIKE '%",
        "\"quoted\" OR \"x*\"",
        "100% real_name",
        "[abc] a_b %%",
        r"back\slash\ and \' escaped",
        "star* *star",
        ")) OR ((",
        "nul\0byte",
        "\u{2019}curly\u{2019} \u{201c}quotes\u{201d}",
        "\u{ff07}fullwidth quote\u{ff07} \u{ff05}",
        "tab\tand\nnewline\r\n",
        "SELECT * FROM SystemIndex",
        "name' AND System.ItemType = 'Directory",
        "NOT CONTAINS(System.ItemPathDisplay, 'x')",
    ];

    #[test]
    fn user_text_cannot_change_the_structure_of_the_query() {
        let mut inputs: Vec<String> = HOSTILE.iter().map(|s| s.to_string()).collect();
        inputs.push("a".repeat(5000));
        inputs.push((0..200).map(|i| format!("word{i}")).collect::<Vec<_>>().join(" "));
        inputs.push("normal words here".into());
        for input in &inputs {
            let n = clean(input).len();
            let fast = fast_steps(input);
            let joined = joined_step(input);
            if n == 0 {
                assert!(fast.is_empty() && joined.is_none(), "{input:?}");
                continue;
            }
            let base = |top: usize| format!("SELECT TOP {top} System.ItemUrl, System.ItemType, System.DateModified FROM SystemIndex WHERE SCOPE=? AND NOT CONTAINS(System.ItemPathDisplay, ?)");
            let contains = " AND CONTAINS(System.FileName, ?)".repeat(n);
            // In the slow pass a word that can follow a hyphen has the extra `LIKE`, the others do not.
            let either: String = clean(input).iter().map(|w| if can_follow_hyphen(w) { " AND (CONTAINS(System.FileName, ?) OR System.FileName LIKE ?)" } else { " AND CONTAINS(System.FileName, ?)" }).collect();
            assert_eq!(fast.len(), 2, "{input:?}");
            assert_eq!(skeleton(&fast[0].sql), format!("{}{contains} ORDER BY System.Search.Rank DESC", base(FAST_ROWS)), "{input:?}");
            assert_eq!(skeleton(&fast[1].sql), format!("{}{contains} AND System.ItemType = ? ORDER BY System.Search.Rank DESC", base(FOLDER_ROWS)), "{input:?}");
            if let Some(j) = &joined {
                assert_eq!(skeleton(&j.sql), format!("{}{either} ORDER BY System.DateModified DESC", base(JOINED_ROWS)), "{input:?}");
            }
            // Every literal that carries typed text holds only letters and digits plus the template's own punctuation.
            for sql in fast.iter().map(|s| &s.sql).chain(joined.iter().map(|s| &s.sql)) {
                for lit in literals(sql).iter().skip(2) {
                    if lit == "Directory" {
                        continue;
                    }
                    let core = lit.trim_matches(['"', '*', '%', '-']);
                    assert!(!core.is_empty() && core.chars().all(char::is_alphanumeric), "typed text got out of its literal: {lit:?} for {input:?}");
                    assert!(!lit.contains('\''), "{lit:?}");
                }
            }
        }
    }

    #[test]
    fn words_with_digits_are_never_substring_scanned() {
        // A digit in the word makes the provider's LIKE scan ten times slower: those words stay full-text prefixes.
        assert!(joined_step("2026").is_none());
        assert!(joined_step("v2 ab").is_none());
        assert!(joined_step("abc123").is_none());
        let j = joined_step("laporan 2026").unwrap();
        assert!(j.sql.contains("LIKE '%-laporan%'"), "{}", j.sql);
        assert!(!j.sql.contains("%-2026%"), "{}", j.sql);
        assert!(j.sql.contains("AND CONTAINS(System.FileName, '\"2026*\"')"), "{}", j.sql);
        // Letters from other alphabets are letters.
        assert!(joined_step("laporán").is_some() && joined_step("名前名").is_some());
    }

    #[test]
    fn the_statements_are_the_expected_ones() {
        let fast = fast_steps("Laporan keu");
        assert_eq!(
            fast[0].sql,
            "SELECT TOP 48 System.ItemUrl, System.ItemType, System.DateModified FROM SystemIndex WHERE SCOPE='file:' AND NOT CONTAINS(System.ItemPathDisplay, '\"node_modules\" OR \"site-packages\" OR \"__pycache__\"') AND CONTAINS(System.FileName, '\"laporan*\"') AND CONTAINS(System.FileName, '\"keu*\"') ORDER BY System.Search.Rank DESC"
        );
        assert!(fast[1].sql.starts_with("SELECT TOP 12 ") && fast[1].sql.contains("System.ItemType = 'Directory'"));
        let joined = joined_step("report").unwrap();
        assert!(joined.sql.contains("(CONTAINS(System.FileName, '\"report*\"') OR System.FileName LIKE '%-report%')"), "{}", joined.sql);
        assert!(joined.sql.ends_with("ORDER BY System.DateModified DESC"));
        assert_eq!((fast[0].rows, fast[1].rows, joined.rows), (FAST_ROWS, FOLDER_ROWS, JOINED_ROWS));
    }

    #[test]
    fn too_short_or_empty_text_asks_the_index_nothing() {
        for input in ["", " ", "r", "x y", "%", "'", "--"] {
            assert!(fast_steps(input).is_empty(), "{input:?}");
            assert!(joined_step(input).is_none(), "{input:?}");
        }
        // The hyphen pass (a substring scan) skips two-letter words.
        assert!(joined_step("re").is_none());
        assert!(joined_step("re doc").is_some(), "one long enough word is enough");
        assert_eq!(fast_steps("re").len(), 2);
    }

    // ---- rows → hits -----------------------------------------------------------------------

    #[test]
    fn index_urls_become_windows_paths() {
        assert_eq!(path_from_url("file:C:/Users/Dika/Documents/Laporan Keuangan.xlsx").as_deref(), Some(r"C:\Users\Dika\Documents\Laporan Keuangan.xlsx"));
        assert_eq!(path_from_url("FILE:d:/a/b").as_deref(), Some(r"d:\a\b"));
        assert_eq!(path_from_url("file:///C:/x/y.txt").as_deref(), Some(r"C:\x\y.txt"));
        assert_eq!(path_from_url("file://server/share/a.txt").as_deref(), Some(r"\\server\share\a.txt"));
        for bad in ["", "C:/x/y", "mapi16:///foo", "file:", "file:relative/path", "file:C:/a\"b", "file:C:/a\nb", "http://x/y", "file:/x"] {
            assert_eq!(path_from_url(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn rows_become_hits_and_noise_is_dropped() {
        let h = hit_from_row("file:C:/Users/x/Docs/Report.pdf", ".pdf", 100, 3).unwrap();
        assert_eq!((h.path.as_str(), h.name.as_str(), h.folder, h.modified, h.order), (r"C:\Users\x\Docs\Report.pdf", "Report.pdf", false, 100, 3));
        let d = hit_from_row("file:C:/Users/x/Docs/2026/", "Directory", 0, 0).unwrap();
        assert_eq!((d.path.as_str(), d.name.as_str(), d.folder), (r"C:\Users\x\Docs\2026", "2026", true));
        // Dependency stores, version control, caches: never shown.
        for url in ["file:C:/p/node_modules/react/index.js", "file:C:/p/.git/config", "file:D:/x/.venv/lib/a.py", "file:C:/$Recycle.Bin/S-1/a.txt", "file:C:/p/__pycache__/m.pyc"] {
            assert_eq!(hit_from_row(url, ".js", 0, 0), None, "{url}");
        }
        assert_eq!(hit_from_row("file:C:/p/node_modules", "Directory", 0, 0), None, "the folder itself too");
        assert!(hit_from_row("file:C:/p/modules/readme.md", ".md", 0, 0).is_some(), "only the exact folder names");
        // Saved searches and libraries are not files; Start Menu shortcuts are the app list's.
        assert_eq!(hit_from_row("file:C:/Users/x/Searches/a.search-ms", ".search-ms", 0, 0), None);
        assert_eq!(hit_from_row("file:C:/Users/x/Libraries/Documents.library-ms", ".library-ms", 0, 0), None);
        assert_eq!(hit_from_row("file:C:/ProgramData/Microsoft/Windows/Start Menu/Programs/Chrome.lnk", ".lnk", 0, 0), None);
        assert!(hit_from_row("file:C:/Users/x/Desktop/Chrome.lnk", ".lnk", 0, 0).is_some(), "a shortcut on the desktop is a file like any other");
        assert_eq!(hit_from_row("mapi16:///x", ".eml", 0, 0), None);
    }

    // ---- ranking ---------------------------------------------------------------------------

    const NOW: i64 = 1_800_000_000;

    #[test]
    fn the_best_name_match_comes_first_whatever_the_index_said() {
        let rows = vec![
            hit(r"C:\a\Old report of 2019 final.docx", false, NOW - 400 * 86_400, 0),
            hit(r"C:\a\report.pdf", false, NOW - 400 * 86_400, 5),
            hit(r"C:\a\report-final.pdf", false, NOW - 400 * 86_400, 6),
            hit(r"C:\a\Reports", true, NOW - 400 * 86_400, 7),
        ];
        let ranked = rank(rows, "report", NOW);
        let names: Vec<&str> = ranked.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(names[0], "report.pdf", "the exact name (without its extension) wins: {names:?}");
        assert_eq!(names.len(), 4);
        assert_eq!(names[3], "Old report of 2019 final.docx", "a later word of a long name is the weakest of these: {names:?}");
    }

    #[test]
    fn recent_items_and_folders_win_ties() {
        let rows = vec![hit(r"C:\a\notes old.txt", false, NOW - 900 * 86_400, 1), hit(r"C:\a\notes new.txt", false, NOW - 3600, 1), hit(r"C:\a\notes", true, NOW - 900 * 86_400, 1)];
        let names: Vec<String> = rank(rows, "notes", NOW).into_iter().map(|h| h.name).collect();
        assert_eq!(names[0], "notes", "an exact folder name beats files that merely start with it");
        assert_eq!(names[1], "notes new.txt", "same match: the one touched today first");
    }

    #[test]
    fn duplicates_are_shown_once_and_the_list_is_capped() {
        let mut rows = vec![hit(r"C:\a\Report.pdf", false, 0, 0), hit(r"c:\A\report.PDF", false, 0, 9)];
        rows.extend((0..20).map(|i| hit(&format!(r"C:\b\report {i}.txt"), false, 0, i)));
        let ranked = rank(rows, "report", NOW);
        assert_eq!(ranked.len(), MAX_FILES);
        assert_eq!(ranked.iter().filter(|h| h.name.eq_ignore_ascii_case("report.pdf")).count(), 1);
        assert_eq!(ranked[0].order, 0, "the first sighting is kept");
    }

    #[test]
    fn build_output_and_system_folders_sink_below_real_documents() {
        let rows = vec![hit(r"C:\p\target\debug\moku.d", false, NOW, 0), hit(r"C:\p\build\moku.log", false, NOW, 1), hit(r"C:\Users\x\Documents\moku notes.txt", false, NOW - 100 * 86_400, 20)];
        let names: Vec<String> = rank(rows, "moku", NOW).into_iter().map(|h| h.name).collect();
        assert_eq!(names[0], "moku notes.txt", "{names:?}");
        assert_eq!(names.len(), 3, "demoted, not dropped: they show when nothing else does");
    }

    #[test]
    fn a_name_with_the_words_in_another_order_still_ranks() {
        let ranked = rank(vec![hit(r"C:\a\keuangan laporan.xlsx", false, 0, 0), hit(r"C:\a\laporan keuangan.xlsx", false, 0, 1)], "laporan keuangan", NOW);
        assert_eq!(ranked[0].name, "laporan keuangan.xlsx", "the typed order is the better match");
        assert_eq!(ranked.len(), 2);
    }

    #[test]
    fn hyphen_joined_words_are_matched_by_the_ranking_too() {
        let ranked = rank(vec![hit(r"C:\a\Laporan-Keuangan-2026.xlsx", false, 0, 0), hit(r"C:\a\Rekap bulanan.xlsx", false, 0, 1)], "keuangan", NOW);
        assert_eq!(ranked[0].name, "Laporan-Keuangan-2026.xlsx");
    }

    #[test]
    fn earlier_rows_are_refined_to_what_is_typed_now() {
        let rows = vec![hit(r"C:\a\report.pdf", false, 0, 0), hit(r"C:\a\repo-notes.txt", false, 0, 1), hit(r"C:\a\Résumé.docx", false, 0, 2)];
        let names = |q: &str| refine(&rows, q).into_iter().map(|h| h.name.as_str()).collect::<Vec<_>>();
        assert_eq!(names("rep"), ["report.pdf", "repo-notes.txt"]);
        assert_eq!(names("repor"), ["report.pdf"], "typing on drops what no longer matches");
        assert_eq!(names("REPORT pdf"), ["report.pdf"], "every typed word has to be in the name");
        assert_eq!(names("resume"), ["Résumé.docx"], "accents do not matter");
        assert!(names("xyz").is_empty() && names("").is_empty() && names("%%").is_empty());
    }

    // ---- composing and showing -------------------------------------------------------------

    #[test]
    fn files_go_below_the_apps_and_two_of_them_stay_on_the_first_screen() {
        let apps = |n: usize| (0..n).map(|i| format!("app{i}")).collect::<Vec<_>>();
        let files = |n: usize| (0..n).map(|i| format!("file{i}")).collect::<Vec<_>>();
        assert_eq!(compose(apps(3), files(2), 7), ["app0", "app1", "app2", "file0", "file1"]);
        let full = compose(apps(7), files(4), 7);
        assert_eq!(&full[..5], ["app0", "app1", "app2", "app3", "app4"], "seven apps would push every file off the first screen");
        assert_eq!(full.len(), 9);
        assert_eq!(compose(apps(7), files(1), 7).len(), 7, "one file takes the room of one app");
        assert_eq!(compose(apps(7), vec![], 7), apps(7), "no files: the apps are untouched");
        assert_eq!(compose(Vec::<String>::new(), files(3), 7), files(3));
    }

    #[test]
    fn a_folder_is_shown_shortened_from_the_middle() {
        assert_eq!(parent_of(r"C:\Users\x\Docs\a.txt"), r"C:\Users\x\Docs");
        assert_eq!(parent_of(r"C:\a.txt"), r"C:\");
        assert_eq!(parent_of(r"C:\Users\x\Docs\"), r"C:\Users\x");
        assert_eq!(display_folder(r"C:\Users\x\Docs", 60), r"C:\Users\x\Docs");
        let long = r"C:\Users\Dika\OneDrive - Company\Documents\Projects\2026\Quarterly\Reports";
        let short = display_folder(long, 40);
        assert!(short.chars().count() <= 40, "{short}");
        assert!(short.starts_with(r"C:\…\") && short.ends_with(r"Quarterly\Reports"), "{short}");
        assert!(display_folder(&format!(r"C:\{}", "a".repeat(200)), 30).chars().count() <= 30, "one huge folder name is cut too");
    }

    #[test]
    fn most_files_share_the_icon_of_their_extension() {
        assert_eq!(icon_key(r"C:\a\Report.PDF"), "ext:.pdf");
        assert_eq!(icon_key(r"D:\x\other\notes.pdf"), "ext:.pdf");
        assert_eq!(icon_key(r"C:\a\README"), "ext:");
        assert_eq!(icon_key(r"C:\a\.gitignore"), "ext:", "a dot file has no extension");
        // A program or picture icon is the file's own.
        assert_eq!(icon_key(r"C:\Tools\Setup.EXE"), r"path:c:\tools\setup.exe");
        assert_eq!(icon_key(r"C:\a\logo.ico"), r"path:c:\a\logo.ico");
        assert_eq!(icon_key(r"C:\a\b.c-d?"), r"path:c:\a\b.c-d?", "an odd extension is not shared");
    }
}
