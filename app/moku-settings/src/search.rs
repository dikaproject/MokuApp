//! The search box above the sidebar: type a word ("lirik", "cuaca", "adzan") and get the settings that
//! mention it, each with the page it lives on. The table is generated from the Slint pages
//! (`search_index.rs`, by `app/tools/gen-search-index.mjs`).

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::search_index::INDEX;
use crate::{Cfg, SearchHit, SettingsWindow};

/// The sidebar labels, in page order (`SECTIONS` in main.rs).
pub const PAGE_NAMES: [&str; 17] = [
    "Umum", "Island", "Tampilan", "Pintasan", "Semua fitur", "Musik & lirik", "Hari ini", "Ibadah", "Fokus & pengingat", "Alat", "Sistem", "Notifikasi",
    "Agen coding", "Tanya AI", "Memori", "Privasi", "Tentang",
];

/// How many answers the box shows at most.
const MAX_HITS: usize = 14;

/// One answer: the setting's title, where it lives, and the page number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub title: &'static str,
    pub page: i32,
}

/// The settings that match every word of `query` (case-insensitive) in their title, their subtitle or the
/// name of their page; titles that match come first.
pub fn find(query: &str) -> Vec<Hit> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    if words.is_empty() {
        return Vec::new();
    }
    let mut hits: Vec<(u8, Hit)> = Vec::new();
    for &(title, subtitle, page) in INDEX {
        // The page headings repeat their page's name: they are the page itself, not a setting.
        let name = PAGE_NAMES[page as usize];
        let (t, s, n) = (title.to_lowercase(), subtitle.to_lowercase(), name.to_lowercase());
        let rank = if words.iter().all(|w| t.contains(w)) {
            0
        } else if words.iter().all(|w| t.contains(w) || n.contains(w)) {
            1
        } else if words.iter().all(|w| t.contains(w) || s.contains(w) || n.contains(w)) {
            2
        } else {
            continue;
        };
        if title == name && rank > 0 {
            continue;
        }
        hits.push((rank, Hit { title, page }));
    }
    hits.sort_by_key(|(rank, _)| *rank);
    hits.into_iter().map(|(_, h)| h).take(MAX_HITS).collect()
}

/// Hook the search box up: `Cfg.search(text)` fills `Cfg.hits`.
pub fn wire(ui: &SettingsWindow) {
    let weak = ui.as_weak();
    ui.global::<Cfg>().on_search(move |q| {
        let Some(ui) = weak.upgrade() else { return };
        let hits: Vec<SearchHit> = find(q.as_str())
            .into_iter()
            .map(|h| SearchHit { title: SharedString::from(h.title), detail: SharedString::from(PAGE_NAMES[h.page as usize]), page: h.page })
            .collect();
        ui.global::<Cfg>().set_hits(ModelRc::new(VecModel::from(hits)));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_names_and_the_index_agree_with_the_sidebar() {
        assert_eq!(PAGE_NAMES.len(), 17);
        assert!(INDEX.iter().all(|(_, _, p)| (0..17).contains(p)), "an entry points at a page that does not exist");
        assert!(INDEX.len() > 100, "the generated index is there");
    }

    #[test]
    fn a_word_finds_its_settings_and_their_page() {
        let lyr = find("lirik");
        assert!(!lyr.is_empty());
        assert_eq!(lyr[0].page, 5, "the lyric switches are on Musik & lirik: {lyr:?}");
        assert!(lyr.iter().any(|h| h.title == "Tampilkan lirik"));
        // Case does not matter, and every word has to match.
        assert_eq!(find("LIRIK dalam").first().map(|h| h.title), Some("Lirik di dalam pil"));
        assert!(find("lirik xyzzy").is_empty());
        assert!(find("   ").is_empty());
    }

    #[test]
    fn a_page_name_finds_the_settings_on_that_page() {
        let hits = find("ibadah");
        assert!(hits.len() > 3 && hits.iter().take(4).all(|h| h.page == 7), "{hits:?}");
        assert!(find("x").len() <= MAX_HITS);
    }

    /// The Dock section (Sistem) and the Mode tugas section (Fokus & pengingat) are found by what a person would type.
    #[test]
    fn search_index_finds_dock() {
        let on = |query: &str, title: &str, page: i32| {
            let hits = find(query);
            assert!(hits.iter().any(|h| h.title == title && h.page == page), "`{query}` should find `{title}` on page {page}: {hits:?}");
        };
        // "dock": the section and its switch, on Sistem.
        let hits = find("dock");
        assert!(!hits.is_empty() && hits[0].page == 10, "{hits:?}");
        on("dock", "Dock", 10);
        on("dock", "Tampilkan Dock di bawah layar", 10);
        // "taskbar": the checkbox that hides it, and the sliders are found by their own names.
        on("taskbar", "Sembunyikan taskbar Windows", 10);
        on("sembunyikan taskbar", "Sembunyikan taskbar Windows", 10);
        on("ikon", "Ukuran ikon Dock", 10);
        on("pembesaran", "Pembesaran ikon", 10);
        // "tugas": Mode tugas, on Fokus & pengingat.
        on("tugas", "Mode tugas", 8);
        on("tugas", "Nyalakan Mode tugas", 8);
    }

    /// The index is generated: a title that was renamed or removed in the pages must not stay searchable.
    #[test]
    fn every_title_is_still_in_the_pages() {
        let pages: String = ["a", "b", "c", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p", "q", "r", "s"]
            .iter()
            .map(|x| std::fs::read_to_string(format!("{}/ui/pages-{x}.slint", env!("CARGO_MANIFEST_DIR"))).unwrap())
            .collect();
        let plain = |s: &str| s.replace("\\\"", "\"").replace("\\\\", "\\");
        let pages = plain(&pages);
        for (title, _, _) in INDEX {
            assert!(pages.contains(&format!("\"{title}\"")), "`{title}` is in search_index.rs but not in the pages: run node app/tools/gen-search-index.mjs");
        }
    }
}
