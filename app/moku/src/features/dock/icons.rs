//! The dock's icons: 128 px premultiplied BGRA, one per item, made by the helper process
//! (`helper::run_icons_sized`: the shell's icon machinery never loads in the island) and kept here
//! as [`Image`]s keyed by [`AppKey`].
//!
//! The cache holds the icons of the items on show and nothing else (a 128 px icon is 64 KB): an item
//! that is no longer current stays [`GONE_AFTER`] (a window closed and opened again, a switch of
//! virtual desktop, and the icon is still there) and is then dropped. [`IconCache::request`] is the
//! one call the view makes with the keys of the items on show: it drops what is stale, asks the
//! helper for what is missing in one batch on a worker, and posts the answer back. The bookkeeping
//! ([`IconCache::sweep`], [`begin`](IconCache::begin), [`finish`](IconCache::finish),
//! [`fail`](IconCache::fail)) is pure, with the clock passed in, so it is unit-tested.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use super::DockState;
use super::model::AppKey;
use crate::app::{App, Ui};
use crate::helper::{Reply, run_icons_sized};
use crate::ui::Image;

/// The size of the icons: sharp at 150 % DPI and magnified.
pub const DOCK_ICON_PX: u32 = 128;
/// How long the icon of an item that is gone is kept.
pub const GONE_AFTER: Duration = Duration::from_secs(30);
/// How long to wait before asking the helper again after it failed.
pub const RETRY_AFTER: Duration = Duration::from_secs(30);

enum Slot {
    /// A worker is asking the helper for it.
    Pending,
    /// The answer: the icon, or `None` when the shell has none (an answer too: not asked again).
    Done(Option<Image>),
    /// The helper run that was to answer failed: nothing is known; asked again when the hold ends.
    Failed,
}

/// One icon to get: the app's `key`, and where to look when the key gives nothing: the image of the app's
/// process (an AppUserModelID that is not in `shell:AppsFolder`: a portable app, a dev build).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ask {
    pub key: AppKey,
    pub fallback: Option<AppKey>,
}

/// What a key gets drawn as.
#[derive(Debug, PartialEq)]
pub enum Picture<'a> {
    /// Its icon.
    Icon(&'a Image),
    /// The shell has no icon for it (or the helper failed, and it is tried again later): a neutral tile
    /// stands in, so the slot is never an empty, clickable gap.
    Fallback,
    /// Not answered yet: nothing is drawn (the icon is on its way, a tile now would only flash).
    Wait,
}

/// What the worker found for one key.
pub enum Answer {
    Icon(Image),
    NoIcon,
    Failed,
}

#[derive(Default)]
pub struct IconCache {
    slots: HashMap<AppKey, Slot>,
    /// Since when no item on show has the key.
    gone: HashMap<AppKey, Instant>,
    /// After a failed helper run, nothing is asked before this.
    hold_until: Option<Instant>,
}

impl IconCache {
    /// The icon of `key`, if it is here (not asked yet, still pending, or no icon: `None`).
    pub fn get(&self, key: &AppKey) -> Option<&Image> {
        match self.slots.get(key) {
            Some(Slot::Done(Some(img))) => Some(img),
            _ => None,
        }
    }

    /// What to draw for `key` now.
    pub fn picture(&self, key: &AppKey) -> Picture<'_> {
        match self.slots.get(key) {
            Some(Slot::Done(Some(img))) => Picture::Icon(img),
            Some(Slot::Done(None)) | Some(Slot::Failed) => Picture::Fallback,
            Some(Slot::Pending) | None => Picture::Wait,
        }
    }

    /// `current` are the keys of the items on show at `now`: whatever is not among them for
    /// [`GONE_AFTER`] is dropped. A key that comes back in time starts again from zero.
    pub fn sweep(&mut self, current: &[AppKey], now: Instant) {
        let live: HashSet<&AppKey> = current.iter().collect();
        self.gone.retain(|k, _| !live.contains(k));
        let mut stale = vec![];
        for k in self.slots.keys().filter(|k| !live.contains(k)) {
            let since = *self.gone.entry(k.clone()).or_insert(now);
            if now.saturating_duration_since(since) >= GONE_AFTER {
                stale.push(k.clone());
            }
        }
        for k in stale {
            self.slots.remove(&k);
            self.gone.remove(&k);
        }
    }

    /// Which of `keys` have to be asked of the helper now: those that are not here, not pending
    /// and not answered (a failed one counts as not here), each once, in the order given; they become pending.
    /// Nothing while a failed run holds asking back ([`fail`](Self::fail)).
    pub fn begin(&mut self, keys: &[AppKey], now: Instant) -> Vec<AppKey> {
        if self.hold_until.is_some_and(|h| now < h) {
            return vec![];
        }
        self.hold_until = None;
        let mut ask = vec![];
        for k in keys {
            if matches!(self.slots.get(k), None | Some(Slot::Failed)) {
                self.slots.insert(k.clone(), Slot::Pending);
                ask.push(k.clone());
            }
        }
        ask
    }

    /// The worker's answers for keys that were pending. A key that is no longer pending (it was dropped while
    /// the helper ran) is ignored. "No icon" is an answer like any other; only a helper that failed
    /// ([`Answer::Failed`]) holds asking back, and only for what it failed on: an app without an icon never
    /// keeps the others waiting.
    pub fn finish(&mut self, results: Vec<(AppKey, Answer)>, now: Instant) {
        let mut failed = false;
        for (k, answer) in results {
            if !matches!(self.slots.get(&k), Some(Slot::Pending)) {
                continue;
            }
            let slot = match answer {
                Answer::Icon(img) => Slot::Done(Some(img)),
                Answer::NoIcon => Slot::Done(None),
                Answer::Failed => {
                    failed = true;
                    Slot::Failed
                }
            };
            self.slots.insert(k, slot);
        }
        if failed {
            self.hold_until = Some(now + RETRY_AFTER);
        }
    }

    /// The helper could not be run at all for `keys`: they are not pending any more and nothing is known
    /// of them (it is not "no icon"); asking starts again [`RETRY_AFTER`] from `now`.
    pub fn fail(&mut self, keys: &[AppKey], now: Instant) {
        self.finish(keys.iter().map(|k| (k.clone(), Answer::Failed)).collect(), now);
    }

    /// Make sure the icons of the items on show (`keys`) are here or on their way: drop the stale ones,
    /// ask the helper for the missing ones in one batch on a worker thread, then, on the UI thread, store
    /// the answer and redraw. Returns at once; call it whenever the items change.
    pub fn request(app: &mut App, asks: &[Ask]) {
        let now = Instant::now();
        let keys: Vec<AppKey> = asks.iter().map(|a| a.key.clone()).collect();
        let ask = {
            let cache = &mut app.state_mut::<DockState>().icons;
            cache.sweep(&keys, now);
            cache.begin(&keys, now)
        };
        if ask.is_empty() {
            return;
        }
        // What the worker is to get: the keys that became pending, each with where else to look.
        let batch: Vec<Ask> = ask.iter().filter_map(|k| asks.iter().find(|a| a.key == *k).cloned()).collect();
        let spawned = std::thread::Builder::new().name("dock-icons".into()).spawn(move || {
            let results = fetch(&batch);
            let failed = results.iter().filter(|(_, a)| matches!(a, Answer::Failed)).count();
            Ui::post(move |app| {
                app.state_mut::<DockState>().icons.finish(results, Instant::now());
                if failed > 0 {
                    log_warn!("dock: the icon helper failed for {failed} app(s); trying again later");
                }
                super::changed(app);
            });
        });
        if spawned.is_err() {
            app.state_mut::<DockState>().icons.fail(&ask, Instant::now());
        }
    }
}

/// Ask the helper for `asks` (a worker's job: it blocks): the keys first, then, for those the shell has no
/// icon for, the image of the app's process.
fn fetch(asks: &[Ask]) -> Vec<(AppKey, Answer)> {
    let names: Vec<String> = asks.iter().map(|a| a.key.parsing_name()).collect();
    let mut replies = run_icons_sized(&names, DOCK_ICON_PX);
    let again = retry_indices(asks, &replies);
    if !again.is_empty() {
        let fallbacks: Vec<String> = again.iter().filter_map(|&i| asks[i].fallback.as_ref().map(AppKey::parsing_name)).collect();
        merge_fallbacks(&mut replies, &again, run_icons_sized(&fallbacks, DOCK_ICON_PX));
    }
    asks.iter()
        .zip(replies)
        .map(|(a, r)| {
            let answer = match r {
                Reply::Icon(i) => Answer::Icon(Image::new(i.w as u32, i.h as u32, i.bgra)),
                Reply::NoIcon => Answer::NoIcon,
                Reply::Failed => Answer::Failed,
            };
            (a.key.clone(), answer)
        })
        .collect()
}

/// Which of `asks` the shell had no icon for (a real answer) and that have somewhere else to look. Pure.
fn retry_indices(asks: &[Ask], replies: &[Reply]) -> Vec<usize> {
    (0..asks.len()).filter(|&i| asks[i].fallback.is_some() && matches!(replies.get(i), Some(Reply::NoIcon))).collect()
}

/// Put what the second look found (`again`, in the order of `indices`) over the first answers. A second look
/// that found nothing leaves "no icon"; one that failed makes it a failure, to be asked again later. Pure.
fn merge_fallbacks(replies: &mut [Reply], indices: &[usize], again: Vec<Reply>) {
    for (&i, r) in indices.iter().zip(again) {
        if !matches!(r, Reply::NoIcon) {
            replies[i] = r;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(p: &str) -> AppKey {
        AppKey::path(p)
    }

    fn img(v: u8) -> Image {
        Image::new(2, 2, vec![v; 16])
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn cache_requests_only_missing_keys() {
        let t0 = Instant::now();
        let mut c = IconCache::default();
        let (a, b, d) = (k(r"c:\a.exe"), k(r"c:\b.exe"), AppKey::aumid("Pkg_8wekyb3d8bbwe!App"));
        // Everything is missing at first; a key listed twice is asked once.
        assert_eq!(c.begin(&[a.clone(), b.clone(), a.clone()], t0), vec![a.clone(), b.clone()]);
        // While the helper runs for them they are not asked again; a new key is asked alone.
        assert!(c.begin(&[a.clone(), b.clone()], t0).is_empty());
        assert_eq!(c.begin(&[a.clone(), d.clone()], t0), vec![d.clone()]);
        // The answers: an icon, and "the shell has none", which is an answer too.
        c.finish(vec![(a.clone(), Answer::Icon(img(1))), (b.clone(), Answer::NoIcon), (d.clone(), Answer::Icon(img(3)))], t0);
        assert_eq!(c.get(&a).map(|i| i.0.bgra[0]), Some(1));
        assert!(c.get(&b).is_none() && c.get(&d).is_some());
        assert!(c.begin(&[a.clone(), b.clone(), d.clone()], t0 + secs(1)).is_empty(), "known keys, with or without an icon, are never asked again");
        let fresh = k(r"c:\new.exe");
        assert_eq!(c.begin(&[a, b, d, fresh.clone()], t0 + secs(2)), vec![fresh], "only the missing one");
        // An answer nobody waits for (its key was dropped meanwhile) is not stored.
        c.finish(vec![(k(r"c:\stranger.exe"), Answer::Icon(img(9)))], t0);
        assert!(c.get(&k(r"c:\stranger.exe")).is_none());
    }

    #[test]
    fn a_failed_run_is_retried_later_not_at_once() {
        let t0 = Instant::now();
        let mut c = IconCache::default();
        let (a, b) = (k(r"c:\a.exe"), k(r"c:\b.exe"));
        assert_eq!(c.begin(&[a.clone()], t0), vec![a.clone()]);
        c.fail(&[a.clone()], t0);
        // On hold for a while, for every key (a helper that failed once will likely fail again).
        assert!(c.begin(&[a.clone(), b.clone()], t0 + secs(5)).is_empty());
        assert!(c.begin(&[a.clone()], t0 + RETRY_AFTER - secs(1)).is_empty());
        // Then it is asked again, and nothing was cached as "no icon".
        assert_eq!(c.begin(&[a.clone(), b.clone()], t0 + RETRY_AFTER), vec![a, b]);
    }

    #[test]
    fn an_app_without_a_shell_icon_is_an_answer_gets_a_tile_and_holds_nothing_back() {
        let t0 = Instant::now();
        let mut c = IconCache::default();
        let (a, none, later) = (k(r"c:\a.exe"), AppKey::aumid("portable.app"), k(r"c:\later.exe"));
        c.begin(&[a.clone(), none.clone()], t0);
        assert_eq!(c.picture(&none), Picture::Wait, "pending: nothing yet, a tile now would only flash");
        assert_eq!(c.picture(&k(r"c:\stranger.exe")), Picture::Wait);
        // The shell has no icon for the one app of its batch: that is an answer, not a failed helper.
        c.finish(vec![(a.clone(), Answer::Icon(img(1))), (none.clone(), Answer::NoIcon)], t0);
        assert!(matches!(c.picture(&a), Picture::Icon(_)));
        assert_eq!(c.picture(&none), Picture::Fallback, "a tile, never an invisible slot");
        // Nothing is held back: another app launched right now is asked for at once.
        assert_eq!(c.begin(&[a.clone(), none.clone(), later.clone()], t0 + secs(1)), vec![later.clone()]);
        // And a batch that is only that app does not stall the next request for 30 s either.
        let mut solo = IconCache::default();
        solo.begin(&[none.clone()], t0);
        solo.finish(vec![(none.clone(), Answer::NoIcon)], t0);
        assert_eq!(solo.begin(&[none.clone(), later.clone()], t0 + secs(1)), vec![later]);
    }

    #[test]
    fn a_helper_that_failed_for_some_keys_holds_only_those_back_and_they_show_a_tile_meanwhile() {
        let t0 = Instant::now();
        let mut c = IconCache::default();
        let (a, b) = (k(r"c:\a.exe"), k(r"c:\b.exe"));
        c.begin(&[a.clone(), b.clone()], t0);
        c.finish(vec![(a.clone(), Answer::Icon(img(1))), (b.clone(), Answer::Failed)], t0);
        assert!(matches!(c.picture(&a), Picture::Icon(_)));
        assert_eq!(c.picture(&b), Picture::Fallback);
        // On hold; then only the failed one is asked again, and it is pending (nothing drawn) until it answers.
        assert!(c.begin(&[a.clone(), b.clone()], t0 + secs(5)).is_empty());
        assert_eq!(c.begin(&[a.clone(), b.clone()], t0 + RETRY_AFTER), vec![b.clone()]);
        assert_eq!(c.picture(&b), Picture::Wait);
        assert!(matches!(c.picture(&a), Picture::Icon(_)), "what was answered stays");
    }

    #[test]
    fn an_app_the_aumid_has_no_icon_for_is_looked_up_by_its_image_and_a_failed_second_look_is_asked_again() {
        let ask = |key: AppKey, fallback: Option<&str>| Ask { key, fallback: fallback.map(k) };
        let asks = vec![
            ask(AppKey::aumid("portable.app"), Some(r"c:\apps\portable.exe")),
            ask(AppKey::aumid("store.app!App"), None),
            ask(k(r"c:\x.exe"), None),
            ask(AppKey::aumid("another.portable"), Some(r"c:\apps\another.exe")),
            ask(AppKey::aumid("fine.app"), Some(r"c:\apps\fine.exe")),
        ];
        let first = vec![Reply::NoIcon, Reply::NoIcon, Reply::Icon(crate::helper::pack::Icon { w: 1, h: 1, bgra: vec![1; 4] }), Reply::NoIcon, Reply::Failed];
        // Only the answers "no icon" with somewhere else to look are asked again (not a failure: it is asked later anyway).
        assert_eq!(retry_indices(&asks, &first), vec![0, 3]);
        assert!(retry_indices(&asks, &[]).is_empty());
        let icon = crate::helper::pack::Icon { w: 1, h: 1, bgra: vec![9; 4] };
        let mut replies = first;
        merge_fallbacks(&mut replies, &[0, 3], vec![Reply::Icon(icon.clone()), Reply::Failed]);
        assert_eq!(replies[0], Reply::Icon(icon), "the image's icon stands in");
        assert_eq!(replies[3], Reply::Failed, "the second look failed: not 'no icon', asked again later");
        assert_eq!(replies[1], Reply::NoIcon, "nowhere else to look: no icon, a tile");
        // A second look that found nothing keeps "no icon".
        let mut replies = vec![Reply::NoIcon];
        merge_fallbacks(&mut replies, &[0], vec![Reply::NoIcon]);
        assert_eq!(replies, vec![Reply::NoIcon]);
    }

    #[test]
    fn cache_drops_icons_of_items_gone_for_30s() {
        let t0 = Instant::now();
        let mut c = IconCache::default();
        let (a, b, none) = (k(r"c:\a.exe"), k(r"c:\b.exe"), k(r"c:\none.exe"));
        c.begin(&[a.clone(), b.clone(), none.clone()], t0);
        c.finish(vec![(a.clone(), Answer::Icon(img(1))), (b.clone(), Answer::Icon(img(2))), (none.clone(), Answer::NoIcon)], t0);
        // Both are current: nothing goes, however long that lasts.
        c.sweep(&[a.clone(), b.clone(), none.clone()], t0 + secs(500));
        assert!(c.get(&a).is_some() && c.get(&b).is_some());
        // b and the icon-less key leave at t0 + 1000: kept for 30 s (it may come straight back: a window
        // closed and opened again, a virtual desktop switch), then dropped.
        let gone = t0 + secs(1000);
        c.sweep(&[a.clone()], gone);
        c.sweep(&[a.clone()], gone + secs(29));
        assert!(c.get(&b).is_some(), "29 s after it left");
        c.sweep(&[a.clone()], gone + secs(30));
        assert!(c.get(&b).is_none(), "30 s after it left");
        assert!(c.get(&a).is_some(), "what is still shown stays");
        // The icon-less key was dropped with it, so a later return asks again.
        assert_eq!(c.begin(&[none.clone(), b.clone()], gone + secs(31)), vec![none, b.clone()]);
        // It was back in time: the clock restarts when it leaves the next time.
        c.finish(vec![(b.clone(), Answer::Icon(img(2)))], gone);
        c.sweep(&[a.clone()], gone + secs(40));
        c.sweep(&[a.clone(), b.clone()], gone + secs(60));
        c.sweep(&[a.clone()], gone + secs(70));
        c.sweep(&[a.clone()], gone + secs(99));
        assert!(c.get(&b).is_some(), "29 s after it left the second time");
        c.sweep(&[a], gone + secs(100));
        assert!(c.get(&b).is_none());
    }
}
