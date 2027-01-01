//! Keyboard hints over a terminal's visible text, as tmux-fingers and kitty's
//! hints do: every link, path and matched pattern shows a short label. Typing
//! the label copies the target; with ⇧ it opens as a ⌘-click would.
//!
//! What gets a label: OSC 8 hyperlinks and URLs, paths and bare names that
//! exist on the pane's host ([`super::scan`] and the same [`super::pathlink`]
//! checks), ids of panes and tabs, and text that matches a pattern
//! ([`BUILT_IN`] and [`HintSettings::patterns`]). Text written as a path that
//! can't be found, or whose machine Tern can't reach (`ssh` in the pane), can
//! still be copied.
//!
//! A label never changes its target. New output scrolls labels with their
//! text, and a label goes once the text under it changes; resizing, another
//! pane, a click or the wheel end the pick.
//!
//! [`HintSettings::patterns`]: crate::settings::HintSettings::patterns

use std::{ops::Range, sync::LazyLock};

use regex::Regex;
use stencil_platform::Event;
use stencil_term::Screen;
use stencil_termview::{Grid, pathlink::Row};
use stencil_ui::{
	Document, EventKind, InlineStyle, Key, NodeId, Tag,
	color::{Rgba, Rgba8},
	css::Property as P,
	gfx::Rect,
};

use super::{
	ARM_MS, Link, MAX_MARKS, MAX_ROWS, Mark, Place, Tern, ask_paths, at, body_of, breaks, cells,
	explicit, grid_shows, host_home, hosts, open_link, phone, scan,
};
use crate::{
	session::{Pane, Session},
	settings::{HintPosition, HintSettings},
};

/// The opacity of the user's highlight color: the text shows through it.
const TINT_ALPHA: u8 = 0x66;

/// The labels' letters, the home row first.
const LETTERS: &[u8; 26] = b"asdfghjklqwertyuiopzxcvbnm";
const CAPACITY: usize = LETTERS.len() * LETTERS.len();

/// What is worth copying in any output: UUIDs, hashes and commit ids, IPv4
/// addresses (with a port) and hexadecimal numbers.
static BUILT_IN: LazyLock<Vec<Regex>> = LazyLock::new(|| {
	[
		r"\b[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}\b",
		r"\b[0-9a-f]{7,128}\b",
		r"\b\d{1,3}(?:\.\d{1,3}){3}(?::\d{1,5})?\b",
		r"\b0x[0-9a-fA-F]+\b",
	]
	.map(|p| Regex::new(p).expect("a built-in pattern"))
	.into()
});

/// What a label stands for.
#[derive(Clone, Debug)]
enum Goal {
	/// Copies its URL, its path as written or its id, or opens.
	Link(Link),
	/// Text with nowhere to go: copies either way.
	Text(String),
}

/// Cells of the terminal's text, followed as output scrolls them.
#[derive(Clone, Debug)]
struct Spot {
	/// Its first row, counted from the first line that ever scrolled off
	/// ([`Screen::lines_pushed`]).
	line:  i64,
	/// Its first cell on that row, and the cell after its last, counted on
	/// across the rows it wraps over.
	cells: Range<u32>,
	/// The text there.
	text:  Vec<char>,
}

struct Hint {
	spot: Spot,
	goal: Goal,
	/// Its text still shows.
	live: bool,
}

/// Keys consumed on press must not send repeats or releases to the shell,
/// even when that press picked a hint and closed the overlay.
#[derive(Default)]
struct Held(Vec<Key>);

struct Picker {
	pane:    u64,
	layer:   NodeId,
	/// The screen's columns and whether it was the alternate one: another
	/// shape is other text.
	shape:   (u16, bool),
	version: u64,
	/// When paths nobody answered for yet count as missing.
	until:   f64,
	/// Links that may get a label and where they are, until their paths are
	/// known.
	marks:   Vec<Mark>,
	spots:   Vec<Spot>,
	/// Matched text, each with its rank where several start together.
	texts:   Vec<(Spot, usize, String)>,
	/// The labeled targets, once the paths are known.
	hints:   Option<Vec<Hint>>,
	prefix:  Option<u8>,
}

/// The first visible row's [`Spot::line`].
fn top(screen: &Screen) -> i64 {
	let pushed = i64::try_from(screen.lines_pushed()).unwrap_or(i64::MAX);
	pushed - i64::try_from(screen.display_offset()).unwrap_or(0)
}

const fn shape(screen: &Screen) -> (u16, bool) {
	(screen.cols(), screen.alt_screen())
}

impl Spot {
	/// The cells `span` of the line starting at visible row `row`.
	fn new(screen: &Screen, row: u16, span: Range<u32>, scratch: &mut Row) -> Option<Self> {
		let width = u32::from(screen.cols().max(1));
		let down = span.start / width;
		let first = row.checked_add(u16::try_from(down).ok()?)?;
		let cells = span.start - down * width..span.end - down * width;
		let text = text_at(screen, first, &cells, scratch);
		Some(Self { line: top(screen) + i64::from(first), cells, text })
	}

	/// The visible row it starts on.
	fn row(&self, screen: &Screen) -> Option<u16> {
		u16::try_from(self.line - top(screen))
			.ok()
			.filter(|&row| row < screen.rows())
	}

	fn shows(&self, screen: &Screen, scratch: &mut Row) -> bool {
		self
			.row(screen)
			.is_some_and(|row| text_at(screen, row, &self.cells, scratch) == self.text)
	}

	fn meets(&self, other: &Self, width: u32) -> bool {
		let span = |s: &Self| {
			let base = s.line * i64::from(width);
			base + i64::from(s.cells.start)..base + i64::from(s.cells.end)
		};
		let (a, b) = (span(self), span(other));
		a.start < b.end && b.start < a.end
	}

	/// Its visible rows' rectangles.
	fn rects(&self, ui: &Document, grid: &Grid, screen: &Screen) -> Vec<Rect> {
		let Some(first) = self.row(screen) else {
			return Vec::new();
		};
		let width = u32::from(screen.cols().max(1));
		let mut out = Vec::new();
		let mut from = self.cells.start;
		while from < self.cells.end {
			let (down, col) = (from / width, from % width);
			let stop = self.cells.end.min((down + 1) * width);
			if let Some(row) = u16::try_from(down).ok().and_then(|d| first.checked_add(d))
				&& row < screen.rows()
				&& grid.row_shows(ui, row, screen.display_offset())
				&& let Some(rect) = cells(ui, grid, row, col, stop - from)
			{
				out.push(rect);
			}
			from = stop;
		}
		out
	}
}

/// The characters in `span`, counted from visible row `first`'s start.
fn text_at(screen: &Screen, first: u16, span: &Range<u32>, scratch: &mut Row) -> Vec<char> {
	let width = u32::from(screen.cols().max(1));
	let rows = span.end.saturating_sub(1) / width + 1;
	let rows = u16::try_from(rows)
		.unwrap_or(u16::MAX)
		.min(screen.rows() - first);
	scratch.read(screen, first, rows);
	scratch
		.chars
		.iter()
		.zip(&scratch.cells)
		.filter(|(_, cell)| span.contains(cell))
		.map(|(&c, _)| c)
		.collect()
}

fn terminal<'a>(
	session: &'a Session,
	stage: &super::super::stage::Stage,
	ui: &Document,
) -> Option<(&'a Pane, &'a Screen, NodeId)> {
	let pane = session.focused()?;
	let body = body_of(ui, stage.pane_root(pane.id)?)?;
	stage.grid_handle(pane.id)?;
	let screen = pane.term.as_ref().or(pane.ended.as_ref())?.screen();
	grid_shows(screen).then_some((pane, screen, body))
}

/// Whether the focused pane shows terminal text to label.
pub(in crate::view) fn available(app: &Tern) -> bool {
	!phone::on(app) && terminal(&app.session, &app.stage, &app.ui).is_some()
}

/// The user's patterns that parse; the first that doesn't is told.
fn own_patterns(app: &mut Tern) -> Vec<Regex> {
	let mut wrong = None;
	let patterns = app
		.session
		.settings
		.hints
		.patterns
		.iter()
		.filter_map(|pattern| {
			Regex::new(pattern)
				.inspect_err(|error| {
					tracing::warn!(pattern, %error, "hint pattern left out");
					wrong.get_or_insert_with(|| pattern.clone());
				})
				.ok()
		})
		.collect();
	if let Some(pattern) = wrong {
		stencil_kit::toast_level(
			&mut app.ui,
			stencil_kit::ToastLevel::Error,
			&stencil_i18n::tr!("core.hints.pattern_does_not_parse"),
			&pattern,
		);
	}
	patterns
}

/// The matches of `patterns` in `chars`, as character ranges: the group named
/// `match` where a pattern has one, else all it matched.
fn matches(chars: &[char], patterns: &[Regex], mut found: impl FnMut(usize, Range<usize>)) {
	let text: String = chars.iter().collect();
	let mut starts: Vec<usize> = text.char_indices().map(|(at, _)| at).collect();
	starts.push(text.len());
	let index = |byte: usize| starts.partition_point(|&s| s < byte);
	for (rank, pattern) in patterns.iter().enumerate() {
		for captures in pattern.captures_iter(&text) {
			let Some(m) = captures.name("match").or_else(|| captures.get(0)) else {
				continue;
			};
			if !m.as_str().trim().is_empty() {
				found(rank, index(m.start())..index(m.end()));
			}
		}
	}
}

/// The hyperlinks in the line at visible row `first`: their cells and URL.
fn hyperlinks(screen: &Screen, first: u16, rows: u16) -> Vec<(Range<u32>, String)> {
	let mut spans: Vec<(Range<u32>, u32)> = Vec::new();
	for r in 0..rows {
		let base = u32::from(r) * u32::from(screen.cols());
		for run in screen.runs(first + r).iter().filter(|run| run.link != 0) {
			let start = base + u32::from(run.col);
			let end = start + u32::from(run.cols);
			match spans.last_mut() {
				Some((span, id)) if *id == run.link && span.end == start => span.end = end,
				_ => spans.push((start..end, run.link)),
			}
		}
	}
	spans
		.into_iter()
		.filter_map(|(span, id)| Some((span, screen.hyperlink(id)?.to_owned())))
		.collect()
}

type Texts = Vec<(Spot, usize, String)>;

/// Everything in view that may get a label. `dir` is where the pane's paths
/// resolve, when Tern can reach them. The links' spots are in their order.
fn collect(
	screen: &Screen,
	dir: Option<(hosts::HostId, &std::path::Path, &std::path::Path)>,
	own: &[Regex],
) -> (Vec<Mark>, Vec<Spot>, Texts) {
	let (mut line, mut scratch, mut written) = (Row::default(), Row::default(), String::new());
	let mut scanned = Vec::new();
	let (host, cwd, home) = dir.map_or_else(
		|| (hosts::LOCAL, None, std::path::Path::new("~")),
		|(host, cwd, home)| (host, Some(cwd), home),
	);
	scan(&mut scanned, &mut line, &mut written, screen, host, cwd, home);

	let (mut linked, mut names, mut texts) = (Vec::new(), Vec::new(), Vec::new());
	let mark = |row: u16, span: Range<u32>, link: Link| Mark {
		row,
		width: screen.cols(),
		start: span.start,
		end: span.end,
		wider: None,
		link,
	};
	let mut lines = Vec::new();
	let mut r = 0;
	while r < screen.rows() {
		let mut last = r;
		while last + 1 < screen.rows() && last - r + 1 < MAX_ROWS && screen.wrapped(last) {
			last += 1;
		}
		lines.push((r, last - r + 1));
		r = last + 1;
	}
	// From the bottom, where the newest output is: names have a budget.
	for (row, rows) in lines.into_iter().rev() {
		for (span, url) in hyperlinks(screen, row, rows) {
			linked.push(mark(row, span, Link::Url { url, hyperlink: true }));
		}
		line.read(screen, row, rows);
		let chars = &line.chars;
		let span = |found: &Range<usize>| line.cells[found.start]..line.cells[found.end];
		let mut text = |rank: usize, found: Range<usize>| {
			if let Some(spot) = Spot::new(screen, row, span(&found), &mut scratch) {
				texts.push((spot, rank, chars[found].iter().collect::<String>()));
			}
		};
		matches(chars, own, &mut text);
		matches(chars, &BUILT_IN, |rank, found| text(own.len() + 1 + rank, found));
		let mut i = 0;
		while i < chars.len() {
			if breaks(chars[i]) {
				i += 1;
				continue;
			}
			let Some(found) = at(chars, i) else {
				while i < chars.len() && !breaks(chars[i]) {
					i += 1;
				}
				continue;
			};
			i = found.span.end.max(i + 1);
			if explicit(chars, &found) {
				text(own.len(), found.path);
			} else if let Some((host, cwd, home)) = dir
				&& names.len() < MAX_MARKS
			{
				let cells = span(&found.span);
				let written: String = chars[found.path].iter().collect();
				let mut path = std::path::PathBuf::new();
				crate::pathlink::resolve_in(&mut path, host, &written, cwd, home);
				let file = super::FileRef { host, path };
				names.push(mark(row, cells, Link::Path { file, written, line: None, col: None }));
			}
		}
	}
	// `Mark::wider` is an index into the scanned marks: they stay first.
	scanned.append(&mut linked);
	scanned.append(&mut names);
	let (mut marks, mut spots) = (Vec::new(), Vec::new());
	for m in scanned {
		if let Some(spot) = Spot::new(screen, m.row, m.start..m.end, &mut scratch) {
			marks.push(m);
			spots.push(spot);
		}
	}
	(marks, spots, texts)
}

/// How much a link is worth against others over the same cells, the least
/// first.
const fn rank(link: &Link) -> u8 {
	match link {
		Link::Url { hyperlink: true, .. } => 0,
		Link::Url { .. } => 1,
		Link::Path { .. } => 2,
		Link::Id(_) => 3,
	}
}

/// The user's colors, as the variables `.tn-hints` reads.
fn colors(settings: &HintSettings) -> InlineStyle {
	let parse = |color: &Option<String>| color.as_deref().and_then(Rgba8::parse_hex);
	let tint = parse(&settings.highlight)
		.map(|Rgba8([r, g, b, a])| Rgba8([r, g, b, if a == u8::MAX { TINT_ALPHA } else { a }]));
	[
		("--hint-fg", parse(&settings.label_text)),
		("--hint-bg", parse(&settings.label_background)),
		("--hint-tint", tint),
	]
	.into_iter()
	.filter_map(|(name, color)| Some((name, color?)))
	.fold(InlineStyle::new(), |style, (name, color)| style.with_var(name, Rgba::from(color)))
}

/// Labels what is in view of the focused pane; its paths are asked about off
/// the UI thread, and the labels show once they answer.
pub(in crate::view) fn start(app: &mut Tern) {
	cancel(app);
	if !available(app) {
		return;
	}
	let own = own_patterns(app);
	let Some((pane, screen, body)) = terminal(&app.session, &app.stage, &app.ui) else {
		return;
	};
	let id = pane.id;
	let host = hosts::host_of(id);
	let home = host_home(host, &mut app.links.home);
	let dir = pane
		.dir
		.host
		.is_none()
		.then_some((host, pane.dir.path.as_path(), home));
	let (marks, spots, texts) = collect(screen, dir, &own);
	let (shape, version) = (shape(screen), screen.version());
	if marks.is_empty() && texts.is_empty() {
		empty(&mut app.ui);
		return;
	}
	// A file made since the last look counts.
	app.links.exists.forget_missing();
	let ui = &mut app.ui;
	let layer = stencil_ui::ui!(retain ui, body => <div class="tn-hints" aria-hidden="true"/>);
	ui.set_style(layer, colors(&app.session.settings.hints));
	let until = ui.now + ARM_MS;
	ui.set_state(ui.root(), Picker {
		pane: id,
		layer,
		shape,
		version,
		until,
		marks,
		spots,
		texts,
		hints: None,
		prefix: None,
	});
	ui.after_for(layer, ARM_MS, |doc| doc.wake_at(doc.now));
}

/// Whether the labels wait for paths to be looked up.
pub(super) fn pending(ui: &Document) -> bool {
	ui.state::<Picker>(ui.root())
		.is_some_and(|p| p.hints.is_none())
}

fn empty(ui: &mut Document) {
	stencil_kit::toast(ui, &stencil_i18n::tr!("core.hints.nothing_in_view"), "");
}

fn cancel(app: &mut Tern) {
	if let Some(p) = app.ui.take_state::<Picker>(app.ui.root()) {
		app.ui.remove(p.layer);
	}
}

/// The screen `p` labels, while it still takes the keys.
fn labeled<'a>(app: &'a Tern, p: &Picker) -> Option<(&'a Screen, NodeId)> {
	if app.ui.layer_owns_keys() || !app.ui.contains(p.layer) {
		return None;
	}
	let (pane, screen, body) = terminal(&app.session, &app.stage, &app.ui)?;
	(pane.id == p.pane && shape(screen) == p.shape).then_some((screen, body))
}

/// The targets to label: what overlaps goes to the better link, then to the
/// text that starts first.
fn resolve(app: &Tern, p: &mut Picker) -> Vec<Hint> {
	let exists = &app.links.exists;
	let host = hosts::host_of(p.pane);
	let width = u32::from(p.shape.0.max(1));
	let mut links: Vec<(Spot, Link)> = p
		.marks
		.iter()
		.zip(&p.spots)
		.filter(|(m, _)| {
			m.eligible(&p.marks, exists)
				&& match &m.link {
					Link::Id(id) => Place::live(&app.session, host, *id).is_some(),
					link => link.found(exists) == Some(true),
				}
		})
		.map(|(m, spot)| (spot.clone(), m.link.clone()))
		.collect();
	links.sort_by_key(|(_, link)| rank(link));
	let mut texts = std::mem::take(&mut p.texts);
	texts
		.sort_by(|(a, x, _), (b, y, _)| (a.line, a.cells.start, x).cmp(&(b.line, b.cells.start, y)));
	let mut out: Vec<Hint> = Vec::new();
	for (spot, goal) in links
		.into_iter()
		.map(|(spot, link)| (spot, Goal::Link(link)))
		.chain(
			texts
				.into_iter()
				.map(|(spot, _, text)| (spot, Goal::Text(text))),
		) {
		if !out.iter().any(|hint| hint.spot.meets(&spot, width)) {
			out.push(Hint { spot, goal, live: true });
		}
	}
	out.sort_by_key(|hint| (hint.spot.line, hint.spot.cells.start));
	// Past what two letters can name, the newest output keeps its labels.
	out.drain(..out.len().saturating_sub(CAPACITY));
	out
}

/// Places the labels after the grid's layout, once the paths are known.
pub(super) fn fit(app: &mut Tern) {
	let root = app.ui.root();
	let Some(mut p) = app.ui.take_state::<Picker>(root) else {
		return;
	};
	if labeled(app, &p).is_none() {
		app.ui.remove(p.layer);
		return;
	}
	if p.hints.is_none() {
		let Tern { session, links, files, ui, .. } = &mut *app;
		ask_paths(&p.marks, &mut links.exists, session, files);
		if ui.now < p.until
			&& p
				.marks
				.iter()
				.any(|m| m.eligible(&p.marks, &links.exists) && m.link.found(&links.exists).is_none())
		{
			ui.set_state(root, p);
			return;
		}
		let hints = resolve(app, &mut p);
		p.hints = Some(hints);
		// Output may have changed while the paths were looked up.
		p.version = 0;
	}
	let Some((screen, body)) = labeled(app, &p) else {
		return;
	};
	let hints = p.hints.as_mut().expect("resolved above");
	if p.version != screen.version() {
		p.version = screen.version();
		let mut scratch = Row::default();
		for hint in hints.iter_mut() {
			hint.live &= hint.spot.shows(screen, &mut scratch);
		}
	}
	if !hints.iter().any(|hint| hint.live) {
		app.ui.remove(p.layer);
		empty(&mut app.ui);
		return;
	}
	let bounds = app.ui.rect_now(body).raw();
	let count = hints.len();
	let at_end = app.session.settings.hints.position == HintPosition::End;
	// The text's tint first, so that the labels stand over it.
	let (mut tints, mut labels) = (Vec::new(), Vec::new());
	let Some(grid) = app.stage.grid(&app.ui, p.pane) else {
		return;
	};
	for (i, hint) in hints.iter().enumerate().filter(|(_, hint)| hint.live) {
		let code = code(i, count);
		if !code.as_bytes().starts_with(p.prefix.as_slice()) {
			continue;
		}
		let rects = hint.spot.rects(&app.ui, grid, screen);
		let Some(&on) = (if at_end { rects.last() } else { rects.first() }) else {
			continue;
		};
		let cell = cells(&app.ui, grid, 0, 0, 1).map_or(on.w, |r| r.w);
		let x = if at_end { on.x + on.w - cell } else { on.x };
		tints.extend(
			rects
				.iter()
				.enumerate()
				.map(|(k, &r)| ((i, k + 1), None, r)),
		);
		labels.push(((i, 0), Some(code), Rect::new(x, on.y, cell, on.h)));
	}
	for i in 0..labels.len() {
		// A label takes a cell a letter, up to its neighbor on its row: on to
		// the next one, or at the text's end back to the one before.
		let (_, code, r) = labels[i];
		let beside = if at_end {
			i.checked_sub(1)
		} else {
			Some(i + 1)
		};
		let beside = beside
			.and_then(|i| labels.get(i))
			.map(|&(_, _, other)| other)
			.filter(|other| (other.y - r.y).abs() < 0.5);
		let room = if at_end {
			r.x + r.w - beside.map_or(bounds.x, |other| other.x + other.w)
		} else {
			beside.map_or(bounds.x + bounds.w, |other| other.x) - r.x
		};
		let letters = code.map_or(1, |code| code.as_bytes().len()) as f32;
		let w = (r.w * letters).min(room).max(r.w);
		if at_end {
			labels[i].2.x -= w - r.w;
		}
		labels[i].2.w = w;
	}
	let paint = |doc: &mut Document, node, _: &(usize, usize), &(code, r): &(Option<Code>, Rect)| {
		let text = code.as_ref().map_or("", Code::as_str);
		stencil_ui::ui!(patch doc, node => <span class:label={code.is_some()}>{text}</span>);
		let mut style = doc.style(node);
		style
			.set(P::Left, r.x - bounds.x)
			.set(P::Top, r.y - bounds.y)
			.set(P::Width, r.w)
			.set(P::Height, r.h);
		if code.is_some() {
			style.set(P::FontSize, (r.h * 0.65).min(r.w * 1.4 / text.len() as f32));
		}
	};
	app.ui.reconcile_children(
		p.layer,
		tints
			.into_iter()
			.chain(labels)
			.map(|(key, code, r)| (p.layer, key, (code, r))),
		|doc, parent, key, entry| {
			let node = doc.create(Tag::Span);
			doc.append(parent, node);
			paint(doc, node, key, entry);
			node
		},
		paint,
	);
	app.ui.set_state(root, p);
}

#[derive(Clone, Copy)]
struct Code([u8; 2]);

impl Code {
	fn as_bytes(&self) -> &[u8] {
		if self.0[1] == 0 {
			&self.0[..1]
		} else {
			&self.0
		}
	}

	fn as_str(&self) -> &str {
		std::str::from_utf8(self.as_bytes()).expect("letters")
	}
}

/// The label of target `i` of `count`: one letter each where they suffice,
/// else two, so that none starts another.
const fn code(i: usize, count: usize) -> Code {
	if count <= LETTERS.len() {
		Code([LETTERS[i], 0])
	} else {
		Code([LETTERS[i / LETTERS.len()], LETTERS[i % LETTERS.len()]])
	}
}

/// Takes the labels' keys before the focused terminal can encode them for its
/// program.
pub(in crate::view) fn install(ui: &mut Document) {
	let body = ui.body();
	for kind in [EventKind::KeyDown, EventKind::KeyUp] {
		ui.on_capture(body, kind, |doc, ev| {
			let Some(press) = ev.key_press() else { return };
			let key = match press.latin_key() {
				Key::Char(c) => Key::Char(c.to_ascii_lowercase()),
				key => key,
			};
			let root = doc.root();
			let mut held = doc.take_state::<Held>(root).unwrap_or_default();
			let known = held.0.iter().position(|&k| k == key);
			let ours = match (ev.kind, known) {
				(EventKind::KeyUp, Some(at)) => {
					held.0.swap_remove(at);
					true
				},
				(EventKind::KeyUp, None) => false,
				(_, Some(_)) => true,
				(_, None) => active(doc),
			};
			if ours && ev.kind == EventKind::KeyDown && known.is_none() {
				held.0.push(key);
				if !press.mods.primary && !press.mods.secondary && !press.mods.alt {
					let open = press.mods.shift;
					super::super::defer_tracked(doc, move |app| choose(app, key, open));
				}
			}
			if !held.0.is_empty() {
				doc.set_state(root, held);
			}
			if ours {
				ev.prevent();
				ev.stop();
			}
		});
	}
	for kind in [EventKind::PointerDown, EventKind::Wheel, EventKind::FocusOut] {
		ui.on_capture(body, kind, move |doc, ev| {
			if kind == EventKind::FocusOut && !doc.has_class(ev.target, "tv-input") {
				return;
			}
			if active(doc) {
				super::super::defer_tracked(doc, cancel);
			}
		});
	}
}

/// Whether the labels, rather than the shell, take input.
pub(in crate::view) fn active(ui: &Document) -> bool {
	ui.state::<Picker>(ui.root()).is_some()
}

/// Whether `event` is text or an edit command that must not reach the
/// terminal under the labels; keys are taken in the document ([`install`]).
pub(in crate::view) fn takes(app: &Tern, event: &Event) -> bool {
	active(&app.ui) && matches!(event, Event::Text(_) | Event::Preedit { .. } | Event::Command(_))
}

/// Another window may get the held keys' releases.
pub(in crate::view) fn window_blurred(app: &mut Tern) {
	cancel(app);
	app.ui.take_state::<Held>(app.ui.root());
}

fn choose(app: &mut Tern, key: Key, open: bool) {
	let root = app.ui.root();
	let Some(mut p) = app.ui.take_state::<Picker>(root) else {
		return;
	};
	if key == Key::Escape || labeled(app, &p).is_none() {
		app.ui.remove(p.layer);
		return;
	}
	let mut picked = None;
	match (key, &p.hints) {
		(Key::Backspace, _) => p.prefix = None,
		(Key::Char(c), Some(hints)) if c.is_ascii_lowercase() => {
			let typed = match p.prefix {
				Some(first) => Code([first, c as u8]),
				None => Code([c as u8, 0]),
			};
			let found = hints
				.iter()
				.enumerate()
				.filter(|(_, hint)| hint.live)
				.map(|(i, hint)| (code(i, hints.len()), hint))
				.find(|(code, _)| code.as_bytes().starts_with(typed.as_bytes()));
			match found {
				Some((code, hint)) if code.as_bytes() == typed.as_bytes() => {
					picked = Some(hint.goal.clone());
				},
				Some(_) => p.prefix = Some(c as u8),
				None => {},
			}
		},
		_ => {},
	}
	let Some(goal) = picked else {
		app.ui.set_state(root, p);
		app.ui.wake_at(app.ui.now);
		return;
	};
	app.ui.remove(p.layer);
	let text = match goal {
		Goal::Link(link) if open => return open_link(app, p.pane, &link),
		Goal::Link(Link::Url { url, .. }) => url,
		Goal::Link(Link::Path { written, .. }) | Goal::Text(written) => written,
		Goal::Link(Link::Id(id)) => id.to_string(),
	};
	app.ui.copy(text.clone());
	stencil_kit::toast(&mut app.ui, &stencil_i18n::tr!("files_carly.file_actions.copied"), &text);
}

#[cfg(test)]
mod tests {
	use std::path::Path;

	use super::*;

	fn screen(cols: u16, rows: u16, text: &str) -> Screen {
		let mut screen = Screen::new(cols, rows);
		screen.feed(text.as_bytes());
		screen
	}

	/// The texts labeled on a host Tern can't reach, in order.
	fn texts(text: &str, own: &[&str]) -> Vec<String> {
		let own: Vec<Regex> = own.iter().map(|p| Regex::new(p).unwrap()).collect();
		let (marks, _, mut texts) = collect(&screen(100, 4, text), None, &own);
		assert!(marks.iter().all(|m| !matches!(m.link, Link::Path { .. })));
		texts.sort_by_key(|(spot, rank, _)| (spot.line, spot.cells.start, *rank));
		let mut kept: Vec<(Spot, String)> = Vec::new();
		for (spot, _, text) in texts {
			if !kept.iter().any(|(k, _)| k.meets(&spot, 100)) {
				kept.push((spot, text));
			}
		}
		kept.into_iter().map(|(_, text)| text).collect()
	}

	#[test]
	fn every_label_is_distinct_and_starts_no_other() {
		for count in [1, LETTERS.len(), LETTERS.len() + 1, CAPACITY] {
			let labels: std::collections::BTreeSet<_> = (0..count)
				.map(|i| code(i, count).as_str().to_owned())
				.collect();
			assert_eq!(labels.len(), count);
			assert!(
				labels
					.iter()
					.zip(labels.iter().skip(1))
					.all(|(a, b)| !b.starts_with(a.as_str()))
			);
		}
	}

	#[test]
	fn patterns_find_what_is_worth_copying() {
		assert_eq!(texts("commit de3d1d2e2 by me, 42 files", &[]), ["de3d1d2e2"]);
		assert_eq!(texts("id 0b5f2c1e-7a7e-4d43-9f0c-2f3f0c6f2a11 at 10.0.0.7:8080 (0xFF)", &[]), [
			"0b5f2c1e-7a7e-4d43-9f0c-2f3f0c6f2a11",
			"10.0.0.7:8080",
			"0xFF"
		]);
		// A path nobody can check is still worth copying, whole.
		assert_eq!(texts("see src/deadbeef1/lib.rs:12", &[]), ["src/deadbeef1/lib.rs"]);
	}

	#[test]
	fn own_patterns_win_where_they_start_together_and_may_name_a_part() {
		assert_eq!(
			texts("fix OPS-42: sha256-ab/cd= key=secret", &[
				"[A-Z]{2,}-[0-9]+",
				"sha256-[a-z/]+=",
				"key=(?<match>[a-z]+)",
			]),
			["OPS-42", "sha256-ab/cd=", "secret"]
		);
	}

	#[test]
	fn a_match_after_wide_characters_covers_its_own_cells() {
		let (.., texts) = collect(&screen(40, 2, "漢字 é de3d1d2e2"), None, &[]);
		let (spot, _, text) = &texts[0];
		assert_eq!((spot.cells.clone(), text.as_str()), (7..16, "de3d1d2e2"));
	}

	#[test]
	fn hyperlinks_are_found_by_their_target_and_names_by_the_directory() {
		let screen = screen(
			60,
			3,
			"README \x1b]8;;https://example.com/366\x1b\\\x1b[31mthe\x1b[1m issue\x1b]8;;\x1b\\\x1b[m",
		);
		let cwd = Path::new("/project");
		let (marks, spots, _) = collect(&screen, Some((hosts::LOCAL, cwd, cwd)), &[]);
		assert!(marks.iter().zip(&spots).any(|(m, spot)| spot.cells == (7..16)
			&& matches!(&m.link, Link::Url { url, hyperlink: true } if url == "https://example.com/366")));
		assert!(marks.iter().any(|m| m.start == 0
			&& matches!(&m.link, Link::Path { file, .. } if file.path == cwd.join("README"))));
	}

	#[test]
	fn a_spot_follows_its_text_as_output_scrolls_and_goes_when_it_changes() {
		let mut screen = screen(10, 4, "one\r\nde3d1d2e2abcdef\r\n");
		let (.., texts) = collect(&screen, None, &[]);
		let (spot, ..) = &texts[0];
		let mut scratch = Row::default();
		assert_eq!((spot.row(&screen), spot.cells.clone()), (Some(1), 0..15), "wraps");
		screen.feed(b"\r\n");
		assert_eq!(spot.row(&screen), Some(0));
		assert!(spot.shows(&screen, &mut scratch));
		screen.feed(b"\x1b[2;1HX");
		assert!(!spot.shows(&screen, &mut scratch), "its second row was overwritten");
	}
}
