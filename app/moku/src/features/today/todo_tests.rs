//! The Today tab over the tasks store: what a typed to-do shows in the launcher preview and how the
//! reminders read it (test module of `today`). The list model itself is tested in `tasks::store`.

use chrono::NaiveDate;

use super::*;
use crate::ui::TextEdit;
use crate::ui::layout::{self, Laid, Op, tests::Fake};

/// Wednesday 2026-11-25 10:00.
fn now() -> NaiveDateTime {
    NaiveDate::from_ymd_opt(2026, 11, 25).unwrap().and_hms_opt(10, 0, 0).unwrap()
}

const ACCENT: Rgba = Rgba::hex(0x1B5CFF, 1.0);

fn laid(n: &Node) -> Laid {
    layout::layout(n, &Fake, 0.0, 0.0, 271.0).1
}

fn texts(l: &Laid) -> Vec<String> {
    l.ops.iter().filter_map(|o| if let Op::Text { t, .. } = o { Some(t.s.clone()) } else { None }).collect()
}

fn actions(l: &Laid) -> Vec<String> {
    l.hits.iter().map(|h| h.action.clone()).collect()
}

fn task(id: u64, text: &str) -> Todo {
    Todo { id, text: text.into(), ..Todo::default() }
}

fn row_of(t: &Todo, time: Option<Time>) -> Laid {
    laid(&todo_row(t, 1_800_000_000, time))
}

fn idle(spent: i64) -> Option<Time> {
    Some(Time { running: false, spent, accent: ACCENT })
}

#[test]
fn the_preview_for_the_launcher_and_the_field() {
    // Only an invented phrase with a time: the label is in the language of the island (Indonesian
    // unless another test changed it), so compare the parts that do not depend on it.
    let (title, label) = preview("rapat jam 15.30", true).unwrap();
    assert_eq!(title, "rapat");
    assert!(label.ends_with("15.30") || label.ends_with("15:30"), "{label}");
    assert!(preview("beli kopi", true).is_none());
    assert!(preview("", true).is_none());
    // The client and the estimate are not part of the title it shows.
    let (title, _) = preview("rapat jam 15.30 @Kopi_Senja ~1j", true).unwrap();
    assert_eq!(title, "rapat");
    // With `[tasks] enabled = false` (the 0.4 to-do) they stay in it, as they will in the added to-do.
    let (title, _) = preview("rapat jam 15.30 @Kopi_Senja ~1j", false).unwrap();
    assert_eq!(title, "rapat @Kopi_Senja ~1j");
}

#[test]
fn a_task_added_with_a_due_time_is_what_the_reminders_pick_up() {
    let mut l = vec![];
    let id = store::add(&mut l, 0, &entry::parse("rapat jam 3 @Kopi_Senja", now()), 1_000).unwrap();
    store::add(&mut l, 0, &entry::parse("beli kopi", now()), 1_000).unwrap();
    let due = l[0].due.expect("a due time");
    assert_eq!(remind::pick(&l, due - 1), None, "not yet");
    assert_eq!(remind::pick(&l, due), Some(id));
    assert_eq!(remind::next_in(&l, due - 60), Some(60));
    // "Selesai" on the pill: done (and stamped), not reminded again, not overdue, no wake-up.
    assert!(store::set_done(&mut l, id, true, due) && store::mark_fired(&mut l, id));
    assert_eq!((l[0].done, l[0].done_at), (true, Some(due)));
    assert_eq!(remind::pick(&l, due + 1), None);
    assert!(!remind::overdue(&l[0], due + 1));
    assert_eq!(remind::next_in(&l, due - 60), None);
    // "Tunda 10 m" on another one arms it again.
    let mut l = l;
    l[0].done = false;
    assert!(store::snooze(&mut l, id, due, remind::SNOOZE_MIN));
    assert_eq!(remind::pick(&l, due + 600), Some(id));
}

#[test]
fn today_row_shows_spent_time() {
    let t = task(7, "Revisi landing page");
    // The time reads as it does in the card ("45 m", "1 j 05 m", a dash under half a minute) ...
    assert!(texts(&row_of(&t, idle(45 * 60))).contains(&"45 m".to_string()));
    assert!(texts(&row_of(&t, idle(3900))).contains(&"1 j 05 m".to_string()));
    assert!(texts(&row_of(&t, idle(12))).contains(&"\u{2013}".to_string()));
    // ... and a task that is not running has the play button, with the card's action.
    let l = row_of(&t, idle(45 * 60));
    assert!(actions(&l).contains(&"tasks.start:7".to_string()), "{:?}", actions(&l));
    assert!(!actions(&l).contains(&"tasks.pause".to_string()));
    assert!(texts(&l).contains(&icons::solid(icons::PLAY).to_string()));
    // The task that runs has pause instead.
    let running = row_of(&t, Some(Time { running: true, spent: 90 * 60, accent: ACCENT }));
    assert!(actions(&running).contains(&"tasks.pause".to_string()) && !actions(&running).iter().any(|a| a.starts_with("tasks.start")), "{:?}", actions(&running));
    assert!(texts(&running).contains(&icons::solid(icons::PAUSE).to_string()) && texts(&running).contains(&"1 j 30 m".to_string()));
    // A done task cannot be started: no button, its time stays.
    let done = Todo { done: true, ..t.clone() };
    let l = row_of(&done, idle(45 * 60));
    assert!(!actions(&l).iter().any(|a| a.starts_with("tasks.start") || a == "tasks.pause"), "{:?}", actions(&l));
    assert!(texts(&l).contains(&"45 m".to_string()));
    // Mode tugas off: the row of the 0.4 to-do, no button and no time. The rest of the row stays.
    let plain = row_of(&t, None);
    assert!(!actions(&plain).iter().any(|a| a.starts_with("tasks.start") || a == "tasks.pause"));
    assert!(!texts(&plain).iter().any(|s| s == "45 m" || s == "\u{2013}"), "{:?}", texts(&plain));
    for a in ["today.todo:7", "today.row:7", "today.edit_start:7", "today.del:7"] {
        assert!(actions(&plain).contains(&a.to_string()) && actions(&l).contains(&a.to_string()), "{a}");
    }
}

#[test]
fn a_long_title_gives_way_to_the_buttons_and_the_time() {
    let t = task(3, &"w".repeat(300));
    let l = row_of(&t, idle(3900));
    for op in &l.ops {
        if let Op::Text { r, t } = op {
            assert!(r.x >= -0.01 && r.x + r.w <= 271.01, "{:?} runs out of the row: {r:?}", &t.s[..t.s.len().min(8)]);
        }
    }
    // The title is the part that is cut: the time keeps its whole width (8 characters, 7 DIP each in the fake).
    let time = l.ops.iter().find_map(|o| if let Op::Text { r, t } = o { (t.s == "1 j 05 m").then_some(*r) } else { None }).expect("the time");
    assert!(time.w >= 56.0 - 0.01, "{time:?}");
    let title = l.ops.iter().find_map(|o| if let Op::Text { r, t } = o { t.s.starts_with("www").then_some(*r) } else { None }).expect("the title");
    assert!(title.w < 300.0 * 7.0 && title.x + title.w <= time.x, "the title ends before the time: {title:?} {time:?}");
}

#[test]
fn a_refused_add_says_why_under_the_field_and_keeps_the_text() {
    let mut typed = TextEdit::new();
    typed.set_text("Revisi landing page");
    for e in [AddError::Full, AddError::Empty] {
        let t = texts(&laid(&add_field_view(&typed, true, ACCENT, true, Some(e))));
        assert!(t.contains(&e.text().to_string()), "{e:?}: {t:?}");
        assert!(t.contains(&"Revisi landing page".to_string()), "the typed words stay in the field: {t:?}");
    }
    // No refusal, no reason.
    let t = texts(&laid(&add_field_view(&typed, true, ACCENT, true, None)));
    assert!(!t.contains(&AddError::Full.text().to_string()));
    // The reason takes the place of the hint of an empty, focused field.
    let empty = TextEdit::new();
    let hint = texts(&laid(&add_field_view(&empty, true, ACCENT, true, None)));
    assert!(hint.iter().any(|s| s.starts_with("mis.")), "{hint:?}");
    let t = texts(&laid(&add_field_view(&empty, true, ACCENT, true, Some(AddError::Empty))));
    assert!(t.contains(&AddError::Empty.text().to_string()) && !t.iter().any(|s| s.starts_with("mis.")), "{t:?}");
}

#[test]
fn a_no_op_edit_changes_nothing() {
    // A title kept from the 0.4 to-do (or from Mode tugas off) can hold `@client ~estimate` words; saving it
    // unchanged must not read them as a client and an estimate and cut the title.
    let words = "Balas email @Kopi_Senja ~1j";
    let mut l = vec![task(1, words), task(2, "Beli kopi")];
    let before = l.clone();
    assert!(!apply_edit(&mut l, 1, words, true, now()), "nothing changed");
    assert_eq!(l, before, "title, client and estimate stay as they were");
    // Spaces around and between the words are not a change either.
    assert!(!apply_edit(&mut l, 1, "  Balas   email @Kopi_Senja  ~1j ", true, now()));
    assert_eq!(l, before);
    assert!(!apply_edit(&mut l, 2, "Beli kopi", true, now()) && l == before);
    // A task with a client keeps it and its title through a no-op as well.
    let mut l = vec![Todo { client: Some("Studio Rana".into()), estimate_min: Some(120), ..task(1, "Desain logo") }];
    let before = l.clone();
    assert!(!apply_edit(&mut l, 1, "Desain logo", true, now()) && l == before);
    // A real edit still goes through and reads its words; an empty name changes nothing; an unknown id neither.
    assert!(apply_edit(&mut l, 1, "Desain logo baru @Kopi_Senja", true, now()));
    assert_eq!((l[0].text.as_str(), l[0].client.as_deref(), l[0].estimate_min), ("Desain logo baru", Some("Kopi Senja"), Some(120)));
    let before = l.clone();
    assert!(!apply_edit(&mut l, 1, "   ", true, now()) && l == before);
    assert!(!apply_edit(&mut l, 9, "x", true, now()) && l == before);
    // With Mode tugas off the words stay in the title, and the same text is still a no-op.
    let mut l = vec![task(1, words)];
    assert!(!apply_edit(&mut l, 1, words, false, now()));
    assert!(apply_edit(&mut l, 1, "Balas email @Kopi_Senja ~2j", false, now()));
    assert_eq!(l[0].text, "Balas email @Kopi_Senja ~2j");
}
