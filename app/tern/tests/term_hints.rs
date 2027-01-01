//! Keyboard hints through Tern's real session: labels over what a program
//! printed, copied or opened by typing them.

use std::fmt::Write as _;

use serde_json::Value;
use stencil_harness::{Session, Viewport};
use stencil_ui::HostRequest;
use tern::{settings::HintPosition, view::Tern};

const DESKTOP: Viewport = Viewport { width: 1280.0, height: 800.0, scale: 1.0 };

/// Runs control line `line`; panics on an error.
fn run(session: &mut Session<Tern>, line: &str) -> Value {
	let (result, _) = session.control(line);
	match result {
		Ok(value) => value.unwrap_or(Value::Null),
		Err(error) => panic!("{line}: {error}"),
	}
}

/// A window in `dir` whose terminal shows `text` alone, from its tenth row.
fn showing(name: &str, dir: &tempfile::TempDir, text: &str) -> Session<Tern> {
	let cwd = dir.path().to_string_lossy().into_owned();
	let mut session =
		Session::<Tern>::new(vec![String::from("--dir"), cwd]).expect("a GPU and a boot");
	session
		.open(name, dir.path().to_path_buf(), DESKTOP, false, "")
		.expect("tern boots");
	run(&mut session, "ready");
	feed(&mut session, dir, &format!("\x1b[3J\x1b[2J\x1b[10;1H{text}"));
	session
}

fn feed(session: &mut Session<Tern>, dir: &tempfile::TempDir, bytes: &str) {
	let file = dir.path().join("output");
	std::fs::write(&file, bytes).expect("write terminal output");
	run(session, &format!("feed {:?}", file.to_str().expect("a UTF-8 path")));
}

/// Shows the hints and returns their labels, top to bottom.
fn hints(session: &mut Session<Tern>) -> Vec<String> {
	run(session, r#"palette "Show hints""#);
	run(session, "key Enter");
	run(session, "link-read");
	run(session, "wait 50");
	labels(session)
}

fn labels(session: &mut Session<Tern>) -> Vec<String> {
	let ui = &session.app().ui;
	ui.query_all(".tn-hints > .label")
		.expect("a selector")
		.into_iter()
		.map(|node| ui.text_content(node))
		.collect()
}

/// What `key` copies, if anything.
fn copied_by(session: &mut Session<Tern>, key: &str) -> Option<String> {
	let mut requests = Vec::new();
	session.app().ui.drain_host_requests(&mut requests);
	requests.clear();
	run(session, &format!("key {key}"));
	session.app().ui.drain_host_requests(&mut requests);
	requests.into_iter().find_map(|request| match request {
		HostRequest::Clipboard { text, .. } => Some(text),
		_ => None,
	})
}

#[test]
fn typing_a_label_copies_its_text_even_after_output_scrolled_it() {
	let dir = tempfile::tempdir().expect("a folder");
	std::fs::write(dir.path().join("notes.md"), "x").expect("a file");
	let mut session =
		showing("term-hints-copy", &dir, "notes.md https://example.com/guide de3d1d2e2 nothing.md");
	assert_eq!(hints(&mut session), ["a", "s", "d"], "a file that is not there gets none");
	assert_eq!(copied_by(&mut session, "d").as_deref(), Some("de3d1d2e2"));
	run(&mut session, "wait 50");
	assert!(labels(&mut session).is_empty());

	assert_eq!(hints(&mut session).len(), 3);
	feed(&mut session, &dir, "\x1b[999;1H\n\n\n\x1b[H");
	run(&mut session, "wait 50");
	assert_eq!(labels(&mut session), ["a", "s", "d"], "they follow their text");
	feed(&mut session, &dir, "\x1b[7;1Hchanged!");
	run(&mut session, "wait 50");
	assert_eq!(labels(&mut session), ["s", "d"], "a label goes with its text");
	assert_eq!(copied_by(&mut session, "s").as_deref(), Some("https://example.com/guide"));
}

#[test]
fn shift_opens_a_path_and_own_patterns_get_labels() {
	let dir = tempfile::tempdir().expect("a folder");
	std::fs::write(dir.path().join("notes.md"), "x").expect("a file");
	let mut session = showing("term-hints-open", &dir, "OPS-42 in notes.md");
	assert_eq!(hints(&mut session), ["a"]);
	run(&mut session, "key Escape");
	run(&mut session, "wait 50");
	assert!(labels(&mut session).is_empty());

	session.app().session.settings.hints.patterns = vec![String::from("[A-Z]{2,}-[0-9]+")];
	assert_eq!(hints(&mut session), ["a", "s"]);
	assert_eq!(copied_by(&mut session, "a").as_deref(), Some("OPS-42"));

	let terminal = session.app().session.focus_id();
	hints(&mut session);
	assert_eq!(copied_by(&mut session, "Shift+s"), None, "it opens instead");
	run(&mut session, "wait 500");
	assert_ne!(session.app().session.focus_id(), terminal, "the file opened in a block");
}

/// The labels' left and right edges, in window pixels.
fn edges(session: &mut Session<Tern>) -> Vec<(f32, f32)> {
	let ui = &mut session.app().ui;
	let nodes = ui.query_all(".tn-hints > .label").expect("a selector");
	nodes
		.into_iter()
		.map(|node| ui.rect_now(node).raw())
		.map(|r| (r.x, r.x + r.w))
		.collect()
}

#[test]
fn labels_at_the_end_cover_the_last_letters_and_stay_apart() {
	let dir = tempfile::tempdir().expect("a folder");
	let mut session = showing("term-hints-end", &dir, "0xaaaa 0xbbbb");
	assert_eq!(hints(&mut session), ["a", "s"]);
	let start = edges(&mut session);
	let cell = start[0].1 - start[0].0;
	run(&mut session, "key Escape");

	session.app().session.settings.hints.position = HintPosition::End;
	assert_eq!(hints(&mut session), ["a", "s"]);
	for (start, end) in start.iter().zip(edges(&mut session)) {
		assert!((end.1 - start.0 - 6.0 * cell).abs() < 1.0, "{start:?} {end:?}");
		assert!((end.1 - end.0 - cell).abs() < 1.0);
	}
	run(&mut session, "key Escape");

	// Two letters each, over matches one cell long and side by side.
	session.app().session.settings.hints.patterns = vec![String::from("[xyz]")];
	feed(&mut session, &dir, &format!("\x1b[2J\x1b[H{}", "xyz ".repeat(12)));
	assert_eq!(hints(&mut session).len(), 36);
	let edges = edges(&mut session);
	assert!(edges.is_sorted_by(|a, b| a.1 <= b.0 + 0.5), "{edges:?}");
	assert!((edges[3].1 - edges[3].0 - 2.0 * cell).abs() < 1.0, "room for both letters");
}

#[test]
fn text_scrolled_back_to_gets_the_labels_and_keeps_them() {
	let dir = tempfile::tempdir().expect("a folder");
	let rows = (0..200).fold(String::new(), |mut rows, i| {
		write!(rows, "row {i} 0xbeef{i:03}\r\n").expect("a string");
		rows
	});
	let mut session = showing("term-hints-scrolled", &dir, &rows);
	run(&mut session, "scroll 100");
	run(&mut session, "wait 300");
	let labels = hints(&mut session);
	assert!(labels.len() > 26 && labels[0] == "aa", "two letters each: {labels:?}");
	run(&mut session, "key a");
	let copied = copied_by(&mut session, "a").expect("the top row's");
	let row: usize = copied["0xbeef".len()..].parse().expect("a row's number");
	assert!((50..110).contains(&row), "{copied} was scrolled back to");

	assert!(!hints(&mut session).is_empty());
	run(&mut session, "scroll 1");
	run(&mut session, "wait 50");
	assert!(!self::labels(&mut session).is_empty(), "scrolled by a key, they follow");
}
