//! The rows that take one reading direction, for renderers that order
//! right-to-left text.

use std::ops::Range;

use super::Shown;
use crate::cell::Prompt;

/// The most rows a block's text is taken from, so a huge wrapped line is not
/// collected whole.
const TEXT_REACH: i64 = 500;

/// How many rows above a block its prompt's mark is looked for: more than a
/// command anyone types takes.
const PROMPT_REACH: i64 = 500;

/// A logical line: a row and the rows it soft-wraps onto.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
	/// Its range rows.
	pub rows:         Range<i64>,
	/// The text of each of its first rows; a wrapped one runs on into the next.
	pub text:         Vec<String>,
	/// Whether it holds a shell's prompt or the command typed at it, going by
	/// the `OSC 133` marks.
	pub prompt_input: bool,
}

impl Shown<'_> {
	/// The block range row `row` of what shows belongs to.
	#[must_use]
	pub fn block_at_range(&self, row: i64) -> Block {
		let wraps = |row| self.line(row).is_some_and(|line| line.wrapped);
		let mut start = row;
		while wraps(start - 1) {
			start -= 1;
		}
		let mut end = row + 1;
		while wraps(end - 1) && self.line(end).is_some() {
			end += 1;
		}
		let text = (start..end.min(start + TEXT_REACH))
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
	fn every_row_of_a_huge_wrapped_line_gets_the_same_answer() {
		let mut screen = Screen::new(2, 4);
		screen.feed(format!("\x1b]133;A\x07{}", "a".repeat(1200)).as_bytes());
		let shown = screen.shown();
		let last = shown.block_at_range(3);
		assert_eq!(last.rows, -596..4);
		assert_eq!(last.text.len(), 500);
		assert!(last.prompt_input);
		assert_eq!(shown.block_at_range(-596), last);
	}
}
