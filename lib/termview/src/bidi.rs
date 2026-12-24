//! Right-to-left text on the cell grid: a row's cells, which the screen holds
//! in logical order (the order they are read and typed in), put in visual
//! order for painting (UAX #9), with the map between the two.
//!
//! Each row is ordered on its own, in the direction of its block ([`Block`]:
//! neighbouring lines of one indent or list, [`base_level`] its rule), so the
//! rows of a mostly Hebrew paragraph all sit at the grid's right edge, those
//! without a Hebrew letter too. Whole cells move: a character keeps its marks
//! and a wide one both its columns. On a screen that never held a
//! right-to-left letter, a row costs a look at its bytes and stays as printed.

use std::{cmp::Ordering, ops::Range};

use stencil_kit::caret::CaretShape;
pub use stencil_term::has_rtl;
use stencil_term::{Block, Lead, PLACEHOLDER_CHAR, Run, Shown};
use stencil_ui::gfx;
use unicode_bidi::{BidiClass, BidiInfo, Level, bidi_class};

use crate::{
	THIN,
	look::{cell_starts, char_cols},
};

/// How a row's columns are reordered for display.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Order {
	/// The row's runs as the screen reports them.
	pub logical: Vec<Run>,
	/// The visual column each logical column shows at.
	visual:      Vec<u16>,
	/// The logical column each visual column shows.
	column:      Vec<u16>,
	/// Whether the text at each visual column reads right to left.
	rtl:         Vec<bool>,
}

/// One character cell of a row in logical order.
struct Cell {
	/// The run it belongs to and where its text is there (`None`: a blank no
	/// run reports).
	text: Option<(usize, Range<usize>)>,
	/// Its first column.
	col:  u16,
	/// The columns it covers.
	cols: u16,
}

/// The words after which a block's side is settled.
const SETTLE_WORDS: usize = 32;

/// From this many words on, right-to-left words leading settles a block's side
/// even within its first row, so rows of that many words or more settle it the
/// same way at any width.
const LATCH_WORDS: usize = 8;

/// The direction `block`'s rows are laid out in: the one rule, which painting
/// applies and the cursor, pointer and selection read back from each row's
/// [`Order`].
///
/// A prompt and its input are left to right, and so are lines drawn with box
/// borders, whose edges then stay in their columns. Other text takes the
/// direction of most of its words, a word (a run between spaces) having that
/// of its first strong character; a tie goes to the first such word. The
/// invisible direction marks don't count: text nobody sees would turn a line
/// round.
///
/// Text arrives a piece at a time, so the count only ever turns a block right
/// to left: it does once right-to-left words lead at the end of its first row
/// or after any later word (or any from the [`LATCH_WORDS`]th on), within its
/// first [`SETTLE_WORDS`]. What is added after a finished row so changes its
/// side at most once, and the side is a function of the screen's text alone.
pub fn base_level(block: &Block) -> Level {
	if block.prompt_input || block.boxed {
		return Level::ltr();
	}
	let mut words = Words::default();
	for (line, text) in block.text.iter().enumerate() {
		// A list item's letter still being typed is not yet its sign.
		if line > 0 && is_list_letter(text) {
			continue;
		}
		// Where the first row ends; a later line is past it from its start.
		let mut row_end = (line == 0).then_some(block.head);
		let mut counted = false;
		for (at, c) in text.char_indices() {
			if row_end.is_some_and(|end| at >= end) {
				row_end = None;
				if words.rtl_leads() {
					return Level::rtl();
				}
			}
			if matches!(c, '\u{200e}' | '\u{200f}') {
				continue;
			}
			let rtl = match bidi_class(without_control(c)) {
				BidiClass::WS | BidiClass::B | BidiClass::S => {
					counted = false;
					continue;
				},
				BidiClass::L if !counted => false,
				BidiClass::R | BidiClass::AL if !counted => true,
				_ => continue,
			};
			counted = true;
			words.add(rtl);
			if (row_end.is_none() || words.total() >= LATCH_WORDS) && words.rtl_leads() {
				return Level::rtl();
			}
			if words.total() == SETTLE_WORDS {
				return Level::ltr();
			}
		}
		if line == 0 && words.total() < LATCH_WORDS && words.rtl_leads() {
			return Level::rtl();
		}
	}
	Level::ltr()
}

/// Whether `text` is one letter, which `.` or `)` would make a list's sign.
fn is_list_letter(text: &str) -> bool {
	let text = text.strip_prefix('(').unwrap_or(text);
	let mut chars = text.chars();
	chars.next().is_some_and(char::is_alphabetic) && chars.next().is_none()
}

/// The words counted so far, by direction.
#[derive(Default)]
struct Words {
	ltr:   usize,
	rtl:   usize,
	/// Whether the first of them reads right to left.
	first: Option<bool>,
}

impl Words {
	fn add(&mut self, rtl: bool) {
		if rtl {
			self.rtl += 1;
		} else {
			self.ltr += 1;
		}
		self.first.get_or_insert(rtl);
	}

	const fn total(&self) -> usize {
		self.ltr + self.rtl
	}

	fn rtl_leads(&self) -> bool {
		match self.rtl.cmp(&self.ltr) {
			Ordering::Greater => true,
			Ordering::Less => false,
			Ordering::Equal => self.first == Some(true),
		}
	}
}

/// The directions one draw asks for, each block's decided once.
#[derive(Default)]
pub struct Bases(Option<(Range<i64>, Level)>);

impl Bases {
	/// The direction of range row `row` of what shows.
	pub fn at(&mut self, shown: Shown<'_>, row: i64) -> Level {
		if let Some((rows, level)) = &self.0
			&& rows.contains(&row)
		{
			return *level;
		}
		let block = shown.block_at_range(row);
		let level = base_level(&block);
		self.0 = Some((block.rows, level));
		level
	}
}

impl Order {
	/// The visual order of a row `cols` columns wide showing `runs`, and the
	/// runs to paint for it; `None` when the row shows as it is. A row with
	/// an OSC 66 block or an image placeholder does too: those are pinned to
	/// their columns. `base` gives the row's direction. It is asked for a row
	/// with a right-to-left letter and, when `held` says the screen may hold
	/// one ([`Shown::holds_rtl`]), for any row with text.
	pub fn of(
		runs: &[Run],
		cols: u16,
		held: bool,
		base: impl FnOnce() -> Level,
	) -> Option<(Self, Vec<Run>)> {
		let own_rtl = runs.iter().any(|run| has_rtl(&run.text));
		if !own_rtl && (!held || runs.iter().all(|run| run.text.trim().is_empty())) {
			return None;
		}
		let base = base();
		if !own_rtl && !base.is_rtl() {
			return None;
		}
		let (cells, text) = cells(runs, cols)?;
		let info = BidiInfo::new(&text, Some(base));
		let [para] = info.paragraphs.as_slice() else {
			return None;
		};
		let levels = info.reordered_levels(para, para.range.clone());
		let mut at = 0;
		// The text of a row without right-to-left letters stays as typed, one
		// left-to-right stretch (a path's `/`, a sentence's full stop), while
		// its indent and signs other than letters take the block's side as the
		// other rows' do.
		let typed = if own_rtl {
			0..0
		} else {
			Lead::of(&text).body..text.trim_end().len()
		};
		let embedded = Level::new(2).ok()?;
		let levels: Vec<Level> = cells
			.iter()
			.map(|cell| {
				let level = if typed.contains(&at) {
					embedded
				} else {
					levels[at]
				};
				at += cell.text.as_ref().map_or(1, |(_, range)| range.len());
				level
			})
			.collect();
		if !levels.iter().any(Level::is_rtl) {
			return None;
		}
		let n = cells.last().map_or(0, |cell| cell.col + cell.cols);
		let mut order = Self {
			logical: runs.to_vec(),
			visual:  vec![0; usize::from(n)],
			column:  Vec::with_capacity(usize::from(n)),
			rtl:     Vec::with_capacity(usize::from(n)),
		};
		let mut shown = Vec::with_capacity(runs.len());
		// The run last added to and its direction: cells continue it.
		let mut open = None;
		for i in BidiInfo::reorder_visual(&levels) {
			let (cell, rtl) = (&cells[i], levels[i].is_rtl());
			let col = order.column.len() as u16;
			for within in 0..cell.cols {
				order.visual[usize::from(cell.col + within)] = col + within;
				order.column.push(cell.col + within);
				order.rtl.push(rtl);
			}
			let Some((run, range)) = &cell.text else {
				open = None;
				continue;
			};
			if open != Some((*run, rtl)) {
				open = Some((*run, rtl));
				let (text, clusters) = Default::default();
				shown.push(Run { text, clusters, col, cols: 0, ..runs[*run].clone() });
			}
			let Some(out) = shown.last_mut() else {
				continue;
			};
			out.clusters.push(out.text.len() as u32);
			out.cols += cell.cols;
			let text = &runs[*run].text[range.clone()];
			match text.chars().next().filter(|_| rtl).and_then(mirror) {
				Some(mirrored) => {
					out.text.push(mirrored);
					out.text.extend(text.chars().skip(1));
				},
				None => out.text.push_str(text),
			}
		}
		for run in &mut shown {
			if run.clusters.len() == run.text.chars().count() {
				run.clusters.clear();
			}
		}
		Some((order, shown))
	}
}

/// The visual column logical column `col` shows at.
pub fn visual(order: Option<&Order>, col: u16) -> u16 {
	order
		.and_then(|order| order.visual.get(usize::from(col)).copied())
		.unwrap_or(col)
}

/// The logical column shown at visual column `col`.
pub fn logical(order: Option<&Order>, col: u16) -> u16 {
	order
		.and_then(|order| order.column.get(usize::from(col)).copied())
		.unwrap_or(col)
}

/// The visual (column, columns) spans `cols` logical columns from `col` show
/// at, left to right.
pub fn spans(order: Option<&Order>, col: u16, cols: u16) -> impl Iterator<Item = (u16, u16)> {
	let range = col..col.saturating_add(cols);
	let mut whole = order.is_none().then_some((col, cols));
	let mut next = 0;
	std::iter::from_fn(move || {
		let Some(order) = order else {
			return whole.take();
		};
		let rest = &order.column[next..];
		let start = rest.iter().position(|c| range.contains(c))?;
		let len = rest[start..]
			.iter()
			.take_while(|c| range.contains(c))
			.count();
		let from = next + start;
		next = from + len;
		Some((from as u16, len as u16))
	})
}

/// Whether the text at visual column `col` reads right to left.
pub fn rtl(order: Option<&Order>, col: u16) -> bool {
	order.is_some_and(|order| order.rtl.get(usize::from(col)) == Some(&true))
}

/// The box of a cursor of `shape` on `cell`: a beam stands before the
/// character, on its right where the text reads right to left (`rtl`).
pub fn caret(shape: CaretShape, cell: gfx::Rect, rtl: bool) -> gfx::Rect {
	let mut rect = shape.of(cell, THIN);
	if rtl {
		rect.x = cell.right() - rect.w;
	}
	rect
}

/// The cells of a row `cols` columns wide showing `runs`, in logical order,
/// and their text (a space for a blank no run reports); `None` when a run's
/// cells don't move freely.
fn cells(runs: &[Run], cols: u16) -> Option<(Vec<Cell>, String)> {
	let mut cells = Vec::with_capacity(usize::from(cols));
	let mut text = String::with_capacity(usize::from(cols) * 2);
	let mut starts = Vec::new();
	let mut next = 0;
	let blanks = |cells: &mut Vec<Cell>, text: &mut String, range: Range<u16>| {
		for col in range {
			cells.push(Cell { text: None, col, cols: 1 });
			text.push(' ');
		}
	};
	for (i, run) in runs.iter().enumerate() {
		if run.multicell.is_some() || run.text.contains(PLACEHOLDER_CHAR) || run.col < next {
			return None;
		}
		let width = char_cols(run)?;
		blanks(&mut cells, &mut text, next..run.col);
		cell_starts(run, &mut starts);
		let ends = starts.iter().skip(1).copied().chain([run.text.len()]);
		let mut col = run.col;
		for (&start, end) in starts.iter().zip(ends) {
			// Only a snapshot's malformed cell has no text.
			if start == end {
				return None;
			}
			cells.push(Cell { text: Some((i, start..end)), col, cols: width });
			col += width;
		}
		text.extend(run.text.chars().map(without_control));
		next = col;
	}
	blanks(&mut cells, &mut text, next..cols);
	Some((cells, text))
}

/// `c`, or for a control that sets the direction of text a neutral character
/// of the same length: invisible, it would let a program show a command or an
/// address in another order than is copied or opened.
const fn without_control(c: char) -> char {
	match c {
		'\u{61c}' => '\u{ad}',
		'\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => '\u{200b}',
		_ => c,
	}
}

/// The character `c` shows as where the text reads right to left (UAX #9
/// rule L4), for the paired punctuation terminals print; `None` when it
/// looks the same.
fn mirror(c: char) -> Option<char> {
	const PAIRS: [(char, char); 14] = [
		('(', ')'),
		('[', ']'),
		('{', '}'),
		('<', '>'),
		('«', '»'),
		('‹', '›'),
		('≤', '≥'),
		('⟨', '⟩'),
		('⟦', '⟧'),
		('⌈', '⌉'),
		('⌊', '⌋'),
		('「', '」'),
		('『', '』'),
		('【', '】'),
	];
	PAIRS.iter().find_map(|&(open, close)| {
		if c == open {
			Some(close)
		} else {
			(c == close).then_some(open)
		}
	})
}

#[cfg(test)]
mod tests {
	use stencil_term::Screen;

	use super::*;

	/// The order of row 0 of a screen `cols` columns wide fed `input`, and
	/// what it shows, a string per column (empty: a wide character's second).
	fn order(input: &str, cols: u16) -> Option<(Order, Vec<String>)> {
		let mut screen = Screen::new(cols, 1);
		screen.feed(input.as_bytes());
		let shown_screen = screen.shown();
		let base = || base_level(&shown_screen.block_at_range(0));
		let (order, runs) = Order::of(&screen.runs(0), cols, shown_screen.holds_rtl(), base)?;
		let mut shown = vec![" ".to_owned(); usize::from(cols)];
		for run in &runs {
			let width = usize::from(char_cols(run).expect("one width"));
			let mut starts = Vec::new();
			cell_starts(run, &mut starts);
			let ends = starts.iter().skip(1).copied().chain([run.text.len()]);
			for (i, (&start, end)) in starts.iter().zip(ends).enumerate() {
				let at = usize::from(run.col) + i * width;
				run.text[start..end].clone_into(&mut shown[at]);
				if width == 2 {
					shown[at + 1].clear();
				}
			}
		}
		Some((order, shown))
	}

	/// What a row 20 columns wide printed as `input` shows.
	fn shown(input: &str) -> String {
		order(input, 20).expect("reordered").1.concat()
	}

	#[test]
	fn hebrew_reads_from_the_right_edge() {
		assert_eq!(shown("שלום עולם"), "           םלוע םולש");
		// Marks stay on their letters.
		let (_, cells) = order("שָׁלוֹם", 6).expect("reordered");
		assert_eq!(cells, [" ", " ", "ם", "וֹ", "ל", "שָׁ"]);
	}

	#[test]
	fn most_words_decide_a_mixed_rows_direction() {
		assert_eq!(shown("abc שלום def"), "abc םולש def        ");
		assert_eq!(shown("שלום abc def"), "םולש abc def        ");
		assert_eq!(shown("abc שלום עולם"), "       םלוע םולש abc");
		assert_eq!(shown("$ שלום"), "              םולש $");
	}

	/// The direction of a block of `lines`, the first row of which is `head`
	/// bytes long (0: the whole first line).
	fn level(lines: &[&str], head: usize) -> Level {
		base_level(&Block {
			rows:         0..lines.len() as i64,
			text:         lines.iter().map(|&line| line.to_owned()).collect(),
			head:         if head == 0 {
				lines.first().map_or(0, |line| line.len())
			} else {
				head
			},
			prompt_input: false,
			boxed:        false,
		})
	}

	#[test]
	fn words_vote_by_their_first_strong_character() {
		let level = |lines: &[&str]| level(lines, 0);
		for none in ["", "12 + (3)", "١٢ + ٣"] {
			assert_eq!(level(&[none]), Level::ltr(), "{none:?}");
		}
		assert_eq!(level(&["12 (שלום) עולם abc"]), Level::rtl());
		// Two against two, and `abc` came first.
		assert_eq!(level(&["abc abc שלום שלום"]), Level::ltr());
		// A line's end parts two words.
		assert_eq!(level(&["abc abc", "שלום שלום שלום"]), Level::rtl());
		// An invisible isolate hides no word from the count.
		assert_eq!(level(&["a \u{2067}שלום שלום\u{2069}"]), Level::rtl());
		// Marks nobody sees add no words.
		assert_eq!(level(&["ls ש \u{200f} \u{200f}"]), Level::ltr());
		assert_eq!(level(&["שלום ls \u{200e} \u{200e}"]), Level::rtl());
	}

	#[test]
	fn a_block_turns_right_to_left_once_and_settles() {
		// The first row leads, and nothing after it turns the block back.
		assert_eq!(level(&["שלום עולם", "one two three four five"], 0), Level::rtl());
		// Right-to-left words leading later turn it, whatever follows them.
		assert_eq!(level(&["ab cd", "שלום עולם טוב ef gh ij kl"], 0), Level::rtl());
		// A first line's end is judged whole, its start is not: one row of
		// fewer than eight words.
		assert_eq!(level(&["שלום is a word"], 0), Level::ltr());
		// The first of its two rows leads, so the second changes nothing.
		let wrapped = "שלום abc def עולם טוב ghi jkl mno";
		assert_eq!(level(&[wrapped], "שלום abc def עולם ".len()), Level::rtl());
		assert_eq!(level(&[wrapped], 0), Level::ltr());
		// Past the settling words, nothing counts.
		let english = ["word"; SETTLE_WORDS].join(" ");
		let hebrew = ["מילה"; 40].join(" ");
		assert_eq!(level(&[&english, &hebrew], 0), Level::ltr());
		assert_eq!(level(&[&hebrew, &english], 0), Level::rtl());
		// A list letter still being typed is not counted.
		assert_eq!(level(&["ab", "א"], 0), Level::ltr());
		assert_eq!(level(&["ab", "(א"], 0), Level::ltr());
		assert_eq!(level(&["ab", "אב אג"], 0), Level::rtl());
	}

	#[test]
	fn numbers_keep_their_digits_and_brackets_enclose_what_they_did() {
		assert_eq!(shown("מחיר 120 (שקל)"), "      (לקש) 120 ריחמ");
		assert_eq!(shown("a (שלום) [12] b"), "a (םולש) [12] b     ");
		assert_eq!(shown("ש <a> {ב}"), "           {ב} <a> ש");
	}

	#[test]
	fn wide_characters_keep_both_columns() {
		let (order, cells) = order("של 日本", 10).expect("reordered");
		assert_eq!(cells.concat(), "   日本 לש");
		assert_eq!((order.visual[3], order.visual[4]), (3, 4), "the first of 日本");
		assert_eq!((order.column[3], order.column[5]), (3, 5));
	}

	#[test]
	fn columns_map_both_ways_and_ranges_to_their_visual_spans() {
		let (order, _) = order("abc שלום def", 14).expect("reordered");
		for col in 0..14 {
			assert_eq!(logical(Some(&order), visual(Some(&order), col)), col);
		}
		assert_eq!(visual(Some(&order), 4), 7, "the first Hebrew letter is the rightmost");
		let spans = |col, cols| spans(Some(&order), col, cols).collect::<Vec<_>>();
		assert_eq!(spans(0, 14), [(0, 14)]);
		assert_eq!(spans(4, 4), [(4, 4)]);
		assert_eq!(spans(2, 4), [(2, 2), (6, 2)], "`c `, then the last two Hebrew columns");
		assert_eq!((visual(None, 5), logical(None, 5)), (5, 5));
		assert_eq!(super::spans(None, 2, 4).collect::<Vec<_>>(), [(2, 4)]);
	}

	#[test]
	fn pens_and_selection_follow_their_characters() {
		let mut screen = Screen::new(8, 1);
		screen.feed("a\x1b[31mשל\x1b[mום".as_bytes());
		screen.select((0, 2), (0, 3));
		let (_, runs) = Order::of(&screen.runs(0), 8, true, Level::ltr).expect("reordered");
		let red = stencil_term::Color::Indexed(1);
		let runs: Vec<_> = runs
			.iter()
			.map(|r| (r.text.as_str(), r.col, r.pen.fg == red, r.selected))
			.collect();
		assert_eq!(runs, [
			("a", 0, false, false),
			("ם", 1, false, false),
			("ו", 2, false, true),
			("ל", 3, true, true),
			("ש", 4, true, false),
		]);
	}

	#[test]
	fn invisible_controls_reorder_nothing() {
		let plain = "root# rm -rf ~/a # ls  א";
		let isolated = "root# \u{2067}\u{2066}rm -rf ~/a \u{2069}#\u{2066} ls\u{2069}\u{2069}  א";
		for input in [plain, isolated, "root# \u{202e}rm -rf ~/a # ls\u{202c}  א"] {
			let (order, _) = order(input, 24).expect("reordered");
			assert_eq!(order.column, (0..24).collect::<Vec<_>>(), "{input:?}");
		}
		assert_eq!(order("kill \u{61c}10 20", 20), None);
		let (order, _) = order("kill \u{61c}10 20 א", 20).expect("reordered");
		assert_eq!(order.column[..11], (0..11).collect::<Vec<_>>());
	}

	#[test]
	fn a_cell_without_text_leaves_its_row_as_it_is() {
		// What a wide character's second column restores as with marks of its
		// own.
		let mut screen = Screen::new(2, 1);
		screen.feed("א".as_bytes());
		let mut runs = screen.runs(0);
		runs.truncate(1);
		runs.push(Run { text: String::new(), clusters: vec![0], col: 1, cols: 1, ..runs[0].clone() });
		assert_eq!(Order::of(&runs, 2, true, Level::ltr), None);
	}

	#[test]
	fn rows_that_show_as_printed_have_no_order() {
		for input in ["", "plain (text) 12", "│ ─ ┤ 日本 é", "\u{202e}abc", "a\u{200f}b"] {
			assert_eq!(order(input, 20), None, "{input:?}");
		}
		// Blocks and image pieces are pinned to their columns.
		assert_eq!(order("\x1b]66;s=1:w=3;ab\x07 שלום", 20), None);
		assert_eq!(order("\u{10eeee}\u{305}\u{305} שלום", 20), None);
	}
}
