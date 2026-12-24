//! The rows that take one reading direction, for renderers that order
//! right-to-left text.

use std::ops::Range;

use super::Shown;
use crate::cell::Prompt;

/// The longest logical line, in rows, that is weighed. A longer one gets no
/// text and no prompt, so it stays left to right, and no draw walks (and
/// unpacks) a whole scrollback for it.
const LINE_REACH: i64 = 500;

/// How many rows above a block its prompt's mark is looked for: more than a
/// command anyone types takes.
const PROMPT_REACH: i64 = 500;

/// A logical line: a row and the rows it soft-wraps onto.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
	/// Its range rows: only some of them for a line too long to weigh.
	pub rows:         Range<i64>,
	/// Each row's text; a wrapped one runs on into the next.
	pub text:         Vec<String>,
	/// Whether it holds a shell's prompt or the command typed at it, going by
	/// the `OSC 133` marks. Output whose `C` mark is missing (never sent, or
	/// gone with its row) counts too.
	pub prompt_input: bool,
}

impl Shown<'_> {
	/// The block range row `row` of what shows belongs to.
	#[must_use]
	pub fn block_at_range(&self, row: i64) -> Block {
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
			return Block { rows: start..end, text: Vec::new(), prompt_input: false };
		}
		let text = (start..end)
			.filter_map(|row| self.line(row))
			.map(|line| {
				let mut text = String::new();
				for col in 0..line.cells().len() {
					line.push_text(col, &mut text);
				}
				text
			})
			.collect();
		Block { rows: start..end, text, prompt_input: self.prompt_input(start..end) }
	}

	/// Whether `rows` hold a prompt or its input: they carry a prompt's mark,
	/// or the nearest mark above them is one.
	fn prompt_input(&self, rows: Range<i64>) -> bool {
		let mark = |row| self.line(row).map(|line| line.prompt);
		let within = || rows.clone().filter_map(mark);
		if within().any(|mark| matches!(mark, Prompt::Start | Prompt::Secondary)) {
			return true;
		}
		if within().any(|mark| mark == Prompt::Output) {
			return false;
		}
		(rows.start - PROMPT_REACH..rows.start)
			.rev()
			.map_while(mark)
			.find(|&mark| mark != Prompt::None)
			.is_some_and(|mark| mark != Prompt::Output)
	}
}

#[cfg(test)]
mod tests {
	use crate::Screen;

	#[test]
	fn a_line_too_long_to_weigh_is_not_walked_whole() {
		let mut screen = Screen::new(2, 4);
		screen.feed(format!("\x1b]133;A\x07{}", "a".repeat(1000)).as_bytes());
		let block = screen.shown().block_at_range(3);
		assert_eq!((block.rows, block.text.len(), block.prompt_input), (-496..4, 500, true));
		// One row more: every row of it gets no text and no prompt.
		screen.feed(b"a");
		for row in [3, -497] {
			let block = screen.shown().block_at_range(row);
			assert!(block.rows.contains(&row), "{row}: {:?}", block.rows);
			assert!(block.rows.end - block.rows.start <= 501, "{:?}", block.rows);
			assert_eq!((block.text.len(), block.prompt_input), (0, false), "row {row}");
		}
	}
}
