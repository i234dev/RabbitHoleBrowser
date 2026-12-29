use super::*;

fn edited(text: &str, edits: &[ImeEdit]) -> (String, usize, Option<(usize, usize)>) {
    let mut b = TextBuffer::new(text);
    let mut composed = None;
    for edit in edits { edit_buffer(&mut b, &mut composed, edit); }
    (b.text.clone(), b.caret, composed)
}

fn compose(text: &str) -> ImeEdit { ImeEdit::Compose { text: text.into(), caret: 1 } }
fn commit(text: &str) -> ImeEdit { ImeEdit::Commit { text: text.into(), caret: 1 } }

#[test]
fn a_field_of_the_browser_composes_deletes_and_moves() {
    assert_eq!(edited("a ", &[compose("h"), compose("ho"), commit("hola"), commit(" ")]), ("a hola ".into(), 7, None));
    assert_eq!(edited("", &[commit("ñ"), compose("😀b"), ImeEdit::Delete { before: 1, after: 0 }]), ("😀b".into(), 5, Some((0, 5))));
    assert_eq!(edited("one two", &[ImeEdit::Recompose { start: -3, end: 0 }, commit("three")]), ("one three".into(), 9, None));
    assert_eq!(edited("one two", &[ImeEdit::Select { start: -7, end: -4 }, commit("x")]).0, "x two");
    assert_eq!(edited("a😀", &[ImeEdit::Delete { before: 2, after: 9 }]).0, "a");
    assert_eq!(edited("ab", &[ImeEdit::Select { start: -1, end: -1 }, compose("x"), ImeEdit::Finish, compose("y")]), ("axyb".into(), 3, Some((2, 3))));
    assert_eq!(edited("ab", &[ImeEdit::Commit { text: "xy".into(), caret: 0 }]).1, 2);
}

fn page(field: u64, input: TextInput, seen: (u64, u32)) -> Option<Target> {
    Some(Target { place: Place::Page { tab: 1, epoch: 1 }, field, input, seen })
}

fn plain(before: &str) -> TextInput {
    TextInput { before: before.into(), whole: (true, true), correct: true, suggest: true, ..Default::default() }
}

fn names(orders: &[Order]) -> Vec<&'static str> {
    orders.iter().map(|o| match o { Order::Start { .. } => "start", Order::Text { .. } => "text", Order::Stop => "stop", Order::Show => "show", Order::Hide => "hide" }).collect()
}

#[test]
fn the_keyboard_comes_with_a_press_and_goes_with_the_focus() {
    let mut ime = Ime::default();
    let press = Instant::now();
    // A script gave the focus: the field is known, the keyboard stays away.
    assert_eq!(names(&ime.follow(page(1, plain(""), (0, 0)), None, false)), ["start"]);
    assert!(ime.follow(page(1, plain(""), (0, 0)), None, false).is_empty());
    assert_eq!(names(&ime.follow(page(1, plain(""), (0, 0)), Some(press), false)), ["show"]);
    assert!(ime.follow(page(1, plain(""), (0, 0)), Some(press), false).is_empty(), "once: the user may put it away");
    // Text of its own session is told with the edit it includes, older ones with none.
    assert_eq!(ime.follow(page(1, plain("a"), (1, 4)), None, false), [Order::Text { session: 1, n: 4, input: plain("a") }]);
    assert_eq!(names(&ime.follow(page(2, plain(""), (1, 4)), None, false)), ["start"]);
    assert_eq!(ime.follow(page(2, plain("b"), (1, 5)), None, false), [Order::Text { session: 2, n: 0, input: plain("b") }]);
    // Other keys: another session. A field that takes none sends it away.
    let number = TextInput { kind: TextKind::Number, ..plain("b") };
    assert_eq!(names(&ime.follow(page(2, number, (2, 0)), None, false)), ["start"]);
    assert_eq!(names(&ime.follow(page(3, TextInput { readonly: true, ..plain("b") }, (2, 0)), Some(press), false)), ["stop", "hide"]);
    assert_eq!(names(&ime.follow(page(4, TextInput { kind: TextKind::NoKeyboard, ..plain("b") }, (2, 0)), Some(press), false)), ["stop"]);
    assert_eq!(names(&ime.follow(page(4, plain("b"), (2, 0)), Some(press), false)), ["start", "show"]);
    assert_eq!(names(&ime.follow(None, None, false)), ["stop", "hide"]);
    assert!(ime.follow(None, Some(press), false).is_empty());
    // The press was on a button whose script gave the focus.
    assert_eq!(names(&ime.follow(page(5, plain(""), (0, 0)), Some(press), false)), ["start", "show"]);
    let again = press + Duration::from_secs(3);
    assert_eq!(names(&ime.follow(page(5, plain(""), (0, 0)), Some(again), false)), ["show"]);
}

#[test]
fn the_kind_of_field_is_the_one_android_knows() {
    let kind = |i: TextInput| keys(&i, false).kind;
    assert_eq!(kind(TextInput { capitals: Capitals::Sentences, ..plain("") }), 0xc0a1);
    assert_eq!(kind(TextInput { capitals: Capitals::Sentences, multiline: true, ..plain("") }), 0x2_c0a1);
    assert_eq!(kind(TextInput { kind: TextKind::Password, capitals: Capitals::Words, multiline: false, ..plain("") }), 0x8_00e1);
    assert_eq!(kind(TextInput { suggest: false, correct: false, ..plain("") }), 0x8_00a1);
    assert_eq!(kind(TextInput { kind: TextKind::Number, ..plain("") }), 2);
    const LEARNS_NOTHING: i32 = 0x0100_0000;
    assert_eq!(keys(&plain(""), false).options & LEARNS_NOTHING, 0);
    assert_ne!(keys(&plain(""), true).options & LEARNS_NOTHING, 0);
    assert_ne!(keys(&TextInput { kind: TextKind::Password, ..plain("") }, false).options & LEARNS_NOTHING, 0);
}

#[test]
fn the_system_is_told_little_and_nothing_of_a_password() {
    let mut long = plain(&"a".repeat(2000));
    short(&mut long);
    assert_eq!(long.before, "");
    let mut secret = TextInput { kind: TextKind::Password, after: "x".into(), ..plain("secret") };
    short(&mut secret);
    assert_eq!((secret.before.as_str(), secret.after.as_str()), ("", ""));
    let b = TextBuffer::new(&"ñ".repeat(400));
    let told = of_buffer(&b, b.text.len(), false);
    assert_eq!((told.before.chars().count(), told.whole), (256, (false, true)));
}

#[test]
fn the_cursor_keys_of_the_keyboard_are_those_of_a_real_one() {
    let shift = Modifiers { shift: true, ..Default::default() };
    assert_eq!(system_key(21, 0), Some(("ArrowLeft", Modifiers::default())));
    assert_eq!(system_key(22, 0x41), Some(("ArrowRight", shift)));
    assert_eq!(system_key(123, 0x1000), Some(("End", Modifiers { ctrl: true, ..Default::default() })));
    // (What writes keeps to what it did.)
    assert_eq!(system_key(67, 0x1), Some(("Backspace", Modifiers::default())));
    assert_eq!(system_key(62, 0), None);
    let mut b = TextBuffer::new("one two");
    for (key, mods, caret, selected) in [("ArrowLeft", Modifiers::default(), 6, None), ("ArrowLeft", shift, 5, Some((5, 6))), ("Home", Modifiers::default(), 0, None), ("ArrowDown", shift, 7, Some((0, 7)))] {
        step_buffer(&mut b, key, mods);
        assert_eq!((b.caret, b.selection()), (caret, selected), "{key}");
    }
}
