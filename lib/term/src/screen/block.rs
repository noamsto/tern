//! The rows that take one reading direction, for renderers that order
//! right-to-left text.
//!
//! A block is a run of logical lines (a row and the rows it soft-wraps onto)
//! with no blank line between them. Two neighbouring lines belong to one block
//! when they have the same indent, when the lower one is indented under a
//! list item or another sign ([`Lead`]), or when the lower one is an item that
//! goes back out to its list. Each pair is judged on its own, so every row of
//! a block finds the same block. Lines drawn with box borders join only one
//! another, and a shell's prompt and input never join other lines.

use std::{collections::VecDeque, ops::Range};

use super::Shown;
use crate::cell::Prompt;

/// The longest logical line, in rows, that is weighed. A longer one gets no
/// text and joins no block, so it stays left to right, and no draw walks (and
/// unpacks) a whole scrollback for it.
const LINE_REACH: i64 = 500;

/// The longest block, in rows, that is weighed. A longer one gets no text, so
/// every row of it stays left to right.
const BLOCK_REACH: i64 = 500;

/// How many rows above a line its prompt's mark is looked for: more than a
/// command anyone types takes.
const PROMPT_REACH: i64 = 500;

/// A block of terminal text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
	/// Its range rows: only some of them for a block too long to weigh.
	pub rows:         Range<i64>,
	/// Each logical line's text, its indent and leading signs left out. Empty
	/// for a block that is not weighed: one too long, or a prompt's.
	pub text:         Vec<String>,
	/// How many bytes of the first text its first row holds.
	pub head:         usize,
	/// Whether it holds a shell's prompt or the command typed at it, going by
	/// the `OSC 133` marks. Output whose `C` mark is missing (never sent, or
	/// gone with its row) counts too.
	pub prompt_input: bool,
	/// Whether its lines are drawn with box borders.
	pub boxed:        bool,
}

impl Block {
	/// A block whose text decides nothing.
	const fn unweighed(rows: Range<i64>, prompt_input: bool) -> Self {
		Self { rows, text: Vec::new(), head: 0, prompt_input, boxed: false }
	}
}

/// What a line of terminal text opens with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lead {
	/// The characters of white space it is indented by.
	pub indent: usize,
	/// Whether a sign follows: a list item's bullet or number, a quote mark,
	/// a gutter.
	pub marked: bool,
	/// Whether it is drawn with box borders.
	pub drawn:  bool,
	/// Where its text starts, past the indent and signs (a byte offset).
	pub body:   usize,
}

impl Lead {
	/// Reads the lead of the line `text`.
	#[must_use]
	pub fn of(text: &str) -> Self {
		let after_indent = text.trim_start();
		let indent = text[..text.len() - after_indent.len()].chars().count();
		let mut rest = after_indent;
		let mut marked = false;
		while let Some(len) = sign(rest) {
			marked = true;
			rest = rest[len..].trim_start();
		}
		let border = |c: char| matches!(c, '\u{2500}'..='\u{257f}');
		let line = after_indent.trim_end();
		let drawn = rest.starts_with(border)
			|| line.starts_with(border) && line.ends_with(border) && line.chars().nth(1).is_some();
		Self { indent, marked, drawn, body: text.len() - rest.len() }
	}
}

/// The length of the sign `text` opens with, one that white space or the end
/// of the line follows.
fn sign(text: &str) -> Option<usize> {
	let word = text.split(char::is_whitespace).next()?;
	let len = if ["[ ]", "[x]", "[X]"].iter().any(|b| text.starts_with(b)) {
		3
	} else if is_bullet(word) || is_number(word) {
		word.len()
	} else {
		return None;
	};
	text[len..]
		.chars()
		.next()
		.is_none_or(char::is_whitespace)
		.then_some(len)
}

/// Whether `word` is a bullet, a quote mark or a gutter.
fn is_bullet(word: &str) -> bool {
	const BULLETS: &str = "-*+•●○◦▪▫‣⁃∙⎿⏺↳│┃▎▏";
	let mut chars = word.chars();
	match (chars.next(), chars.next()) {
		(Some(c), None) if BULLETS.contains(c) => true,
		(Some(_), _) => word.chars().all(|c| c == '>'),
		(None, _) => false,
	}
}

/// Whether `word` numbers a list item: `1.`, `2)`, `(3)`, or a letter the
/// same way.
fn is_number(word: &str) -> bool {
	let (open, word) = match word.strip_prefix('(') {
		Some(rest) => (true, rest),
		None => (false, word),
	};
	let Some(count) = word
		.strip_suffix(')')
		.or_else(|| word.strip_suffix('.').filter(|_| !open))
	else {
		return false;
	};
	let mut chars = count.chars();
	let letter = chars.next().is_some_and(char::is_alphabetic) && chars.next().is_none();
	letter || !count.is_empty() && count.bytes().all(|b| b.is_ascii_digit())
}

/// Whether `text` has a letter or number of a right-to-left script.
///
/// Bidi controls don't count: they never reorder a row. A row without such
/// characters keeps its text in typed order, but may still move to the side of
/// its block.
#[must_use]
pub fn has_rtl(text: &str) -> bool {
	// The UTF-8 lead bytes of those characters: Latin, box drawing and CJK
	// text have none of them.
	text.bytes().any(|b| matches!(b, 0xd6..=0xe0 | 0xef | 0xf0))
		&& text.chars().any(|c| {
			matches!(
				c,
				'\u{590}'..='\u{61b}'
					| '\u{61d}'..='\u{8ff}'
					| '\u{fb1d}'..='\u{fdff}'
					| '\u{fe70}'..='\u{fefe}'
					| '\u{10800}'..='\u{10fff}'
					| '\u{1e800}'..='\u{1efff}'
			)
		})
}

/// A logical line, read.
struct Para {
	rows: Range<i64>,
	text: String,
	/// How many bytes of `text` the first row holds.
	head: usize,
	lead: Lead,
}

impl Para {
	/// Nothing to read on it.
	fn blank(&self) -> bool {
		!self.lead.drawn && self.text[self.lead.body..].trim_end().is_empty()
	}

	/// Whether `below`, the next line, is part of this one's block.
	fn joins(&self, below: &Self) -> bool {
		let (above, under) = (self.lead, below.lead);
		if self.blank() || below.blank() || above.drawn != under.drawn {
			return false;
		}
		under.indent == above.indent
			|| !under.drawn
				&& (above.marked && under.indent > above.indent
					|| under.marked && above.indent > under.indent)
	}
}

impl Shown<'_> {
	/// The block range row `row` of what shows belongs to.
	#[must_use]
	pub fn block_at_range(&self, row: i64) -> Block {
		let rows = match self.line_rows(row) {
			Ok(rows) => rows,
			Err(rows) => return Block::unweighed(rows, false),
		};
		if self.prompt_input(rows.clone()) {
			return Block::unweighed(rows, true);
		}
		let first = self.read(rows);
		let boxed = first.lead.drawn;
		let mut len = first.rows.end - first.rows.start;
		let mut lines = VecDeque::from([first]);
		// Down first: a draw asks for its rows top to bottom, so the range of
		// a block too long to weigh then covers the rest of them.
		while len <= BLOCK_REACH
			&& let Some(last) = lines.back()
			&& let Some(rows) = self.neighbour(last.rows.end)
			&& self.mark(rows.clone()) == Prompt::None
		{
			let below = self.read(rows);
			if !last.joins(&below) {
				break;
			}
			len += below.rows.end - below.rows.start;
			lines.push_back(below);
		}
		while len <= BLOCK_REACH
			&& let Some(top) = lines.front()
			// An output mark starts a block.
			&& self.mark(top.rows.clone()) != Prompt::Output
			&& let Some(rows) = self.neighbour(top.rows.start - 1)
			&& self.mark(rows.clone()) != Prompt::Start
		{
			let above = self.read(rows);
			if !above.joins(top) {
				break;
			}
			len += above.rows.end - above.rows.start;
			lines.push_front(above);
		}
		let span = |lines: &VecDeque<Para>| {
			lines.front().map_or(0, |l| l.rows.start)..lines.back().map_or(0, |l| l.rows.end)
		};
		if len > BLOCK_REACH {
			return Block::unweighed(span(&lines), false);
		}
		self.drop_input(&mut lines);
		let head = lines
			.front()
			.map_or(0, |l| l.head.saturating_sub(l.lead.body));
		let rows = span(&lines);
		let text = lines
			.into_iter()
			.map(|mut line| {
				line
					.text
					.truncate(line.text.trim_end().len().max(line.lead.body));
				line.text.split_off(line.lead.body)
			})
			.collect();
		Block { rows, text, head, prompt_input: false, boxed }
	}

	/// The rows of the logical line holding `row`; some of them, as an error,
	/// for one longer than [`LINE_REACH`].
	fn line_rows(&self, row: i64) -> Result<Range<i64>, Range<i64>> {
		let wraps = |row| self.line(row).is_some_and(|line| line.wrapped);
		let mut start = row;
		while row - start < LINE_REACH && wraps(start - 1) {
			start -= 1;
		}
		let mut end = row + 1;
		while end - start <= LINE_REACH && wraps(end - 1) && self.line(end).is_some() {
			end += 1;
		}
		if end - start > LINE_REACH {
			Err(start..end)
		} else {
			Ok(start..end)
		}
	}

	/// The rows of the logical line holding `row`, when there is one short
	/// enough to join a block.
	fn neighbour(&self, row: i64) -> Option<Range<i64>> {
		self.line(row)?;
		self.line_rows(row).ok()
	}

	/// Reads the logical line `rows`.
	fn read(&self, rows: Range<i64>) -> Para {
		let mut text = String::new();
		let mut head = None;
		for line in rows.clone().filter_map(|row| self.line(row)) {
			let end = if line.wrapped {
				line.cells().len()
			} else {
				line.content_len()
			};
			line.push_texts(end, &mut text);
			head.get_or_insert(text.len());
		}
		let lead = Lead::of(&text);
		Para { rows, head: head.unwrap_or(0), text, lead }
	}

	/// The mark the logical line `rows` carries: a prompt's ([`Prompt::Start`]
	/// for either kind) before an output's.
	fn mark(&self, rows: Range<i64>) -> Prompt {
		let mut found = Prompt::None;
		for line in rows.filter_map(|row| self.line(row)) {
			match line.prompt {
				Prompt::Start | Prompt::Secondary => return Prompt::Start,
				Prompt::Output => found = Prompt::Output,
				Prompt::None => {},
			}
		}
		found
	}

	/// Takes off `lines` those at its top that are prompt input: unmarked
	/// ones within [`PROMPT_REACH`] of a prompt's mark, which answer so when
	/// asked on their own.
	fn drop_input(&self, lines: &mut VecDeque<Para>) {
		let Some(top) = lines.front().map(|l| l.rows.start) else {
			return;
		};
		if self.mark(top..lines[0].rows.end) != Prompt::None {
			return;
		}
		let nearest = (top - PROMPT_REACH..top)
			.rev()
			.map_while(|row| self.line(row).map(|line| (row, line.prompt)))
			.find(|&(_, mark)| mark != Prompt::None);
		let Some((at, Prompt::Start | Prompt::Secondary)) = nearest else {
			return;
		};
		while lines
			.front()
			.is_some_and(|l| l.rows.start <= at + PROMPT_REACH)
		{
			lines.pop_front();
		}
	}

	/// Whether `rows` hold a prompt or its input: they carry a prompt's mark,
	/// or the nearest mark above them is one.
	fn prompt_input(&self, rows: Range<i64>) -> bool {
		match self.mark(rows.clone()) {
			Prompt::Start | Prompt::Secondary => return true,
			Prompt::Output => return false,
			Prompt::None => {},
		}
		(rows.start - PROMPT_REACH..rows.start)
			.rev()
			.map_while(|row| self.line(row).map(|line| line.prompt))
			.find(|&mark| mark != Prompt::None)
			.is_some_and(|mark| mark != Prompt::Output)
	}
}

#[cfg(test)]
mod tests {
	use super::Lead;
	use crate::Screen;

	/// The rows of the block row `row` is in.
	fn rows(screen: &Screen, row: i64) -> (i64, i64) {
		let rows = screen.shown().block_at_range(row).rows;
		(rows.start, rows.end)
	}

	/// The blocks of `input` on a screen 30 columns wide, as the row ranges
	/// covering its printed rows; asserts every row of one finds it.
	fn blocks(input: &str) -> Vec<(i64, i64)> {
		let mut screen = Screen::new(30, 24);
		screen.feed(input.replace('\n', "\r\n").as_bytes());
		let printed = input.split('\n').count() as i64;
		let mut found: Vec<(i64, i64)> = Vec::new();
		for row in 0..printed {
			let block = rows(&screen, row);
			assert!((block.0..block.1).contains(&row), "{row}: {block:?}");
			if found.last() != Some(&block) {
				assert!(found.last().is_none_or(|last| last.1 <= block.0), "{input:?}: {found:?}");
				found.push(block);
			}
		}
		found
	}

	#[test]
	fn a_lead_is_the_indent_and_the_signs_before_a_lines_text() {
		fn lead(text: &str) -> (usize, bool, bool, &str) {
			let lead = Lead::of(text);
			(lead.indent, lead.marked, lead.drawn, &text[lead.body..])
		}
		assert_eq!(lead("plain text"), (0, false, false, "plain text"));
		assert_eq!(lead("  ⎿  Read 3 lines"), (2, true, false, "Read 3 lines"));
		for marked in [
			"- x", "* x", "• x", "● x", "> x", ">> x", "│ x", "1. x", "12) x", "(3) x", "a) x",
			"א. x", "- [x] x", "> - x",
		] {
			assert_eq!(lead(marked), (0, true, false, "x"), "{marked:?}");
		}
		for unmarked in ["-x", "e.g. x", "1.5 x", "ab) x", "$ x"] {
			assert_eq!(lead(unmarked), (0, false, false, unmarked), "{unmarked:?}");
		}
		for drawn in ["│ x │", "╭──╮", "└── x", "│   └── x", "────", "│      │"]
		{
			assert!(lead(drawn).2, "{drawn:?}");
		}
		for prose in ["a ─ b", "x │ y ├ z", "x ─", "│ x", "│"] {
			assert!(!lead(prose).2, "{prose:?}");
		}
	}

	#[test]
	fn neighbouring_lines_with_one_indent_are_a_block_until_a_blank_one() {
		assert_eq!(blocks("a\nb\n\nc\nd"), [(0, 2), (2, 3), (3, 5)]);
		assert_eq!(blocks("a\n    b\n    c\nd"), [(0, 1), (1, 3), (3, 4)]);
		assert_eq!(blocks("> a\n>\n> b"), [(0, 1), (1, 2), (2, 3)]);
	}

	#[test]
	fn a_list_keeps_its_items_and_their_continuations_together() {
		assert_eq!(blocks("- a\n  more\n- b\n  more\n- c"), [(0, 5)]);
		assert_eq!(blocks(" 9. a\n    more\n10. b\n    more"), [(0, 4)]);
		assert_eq!(blocks("● title\n  text\n  - a\n    - b\n      more\n  - c"), [(0, 6)]);
		assert_eq!(blocks("  ⎿  out\n     more"), [(0, 2)]);
	}

	#[test]
	fn boxed_lines_join_one_another_only() {
		assert_eq!(blocks("text\n┌────┐\n│ ab │\n└────┘\ntext"), [
			(0, 1),
			(1, 4),
			(4, 5)
		]);
	}

	#[test]
	fn a_prompt_parts_the_outputs_around_it() {
		let input = "\x1b]133;C\x07one\ntwo\n\x1b]133;A\x07$ cmd\n\x1b]133;C\x07three\nfour";
		assert_eq!(blocks(input), [(0, 2), (2, 3), (3, 5)]);
	}

	#[test]
	fn a_block_is_the_same_from_every_row_where_the_prompt_is_out_of_reach() {
		let mut screen = Screen::new(10, 2);
		// No `C` mark: what is within reach of the prompt reads as its input,
		// here the first ten rows of a paragraph of twenty.
		let input = format!("\x1b]133;A\x07$ a{}{}", "\r\n".repeat(491), "x\r\n".repeat(19) + "x");
		screen.feed(input.as_bytes());
		let below = screen.shown().block_at_range(1);
		assert_eq!((below.rows.clone(), below.prompt_input), (-8..2, false));
		for row in below.rows.clone() {
			assert_eq!(screen.shown().block_at_range(row), below, "{row}");
		}
		for row in -18..-8 {
			let above = screen.shown().block_at_range(row);
			assert_eq!((above.rows, above.prompt_input), (row..row + 1, true));
		}
	}

	#[test]
	fn two_marks_on_one_line_make_it_a_prompts() {
		let mut screen = Screen::new(4, 4);
		screen.feed(b"\x1b]133;A\x07abcde\x1b]133;C\x07f\r\nout");
		assert!(screen.shown().block_at_range(0).prompt_input);
		assert_eq!((rows(&screen, 0), rows(&screen, 1)), ((0, 2), (0, 2)));
		assert_eq!(rows(&screen, 2), (2, 3));
	}

	#[test]
	fn a_line_too_long_to_weigh_is_not_walked_whole() {
		let mut screen = Screen::new(2, 4);
		screen.feed(format!("\x1b]133;A\x07{}", "a".repeat(1000)).as_bytes());
		let block = screen.shown().block_at_range(3);
		assert_eq!((block.rows, block.prompt_input), (-496..4, true));
		// One row more: every row of it gets no text and no prompt.
		screen.feed(b"a");
		for row in [3, -497] {
			let block = screen.shown().block_at_range(row);
			assert!(block.rows.contains(&row), "{row}: {:?}", block.rows);
			assert!(block.rows.end - block.rows.start <= 501, "{:?}", block.rows);
			assert_eq!((block.text.len(), block.prompt_input), (0, false), "row {row}");
		}
	}

	#[test]
	fn a_block_over_the_limit_is_not_weighed_from_any_row() {
		let mut screen = Screen::new(10, 4);
		screen.feed(format!("abc{}", "\r\nabc".repeat(499)).as_bytes());
		assert_eq!(screen.shown().block_at_range(3).text.len(), 500);
		screen.feed(b"\r\nabc\r\nabc\r\nabc");
		for row in -499..4 {
			let block = screen.shown().block_at_range(row);
			assert!(block.text.is_empty(), "{row}");
			assert!(block.rows.contains(&row), "{row}: {:?}", block.rows);
			assert!(block.rows.end - block.rows.start <= 501, "{:?}", block.rows);
		}
		// From the top of a screen, the range covers the rows below.
		assert!(screen.shown().block_at_range(0).rows.contains(&3));
	}
}
