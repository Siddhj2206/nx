//! Terminal output for kuiper.

use std::cell::{Cell, RefCell};
use std::fmt::Display;
use std::io::{self, IsTerminal, Write};
use std::rc::Rc;

mod problem;
pub use problem::Problem;

pub const SYM_STEP: &str = "›";
pub const SYM_UPGRADED: &str = "↑";
pub const SYM_ADDED: &str = "+";
pub const SYM_REMOVED: &str = "-";
pub const SYM_FETCH: &str = "↓";
pub const SYM_DONE: &str = "✓";
pub const SYM_WARN: &str = "!";
pub const SYM_ERROR: &str = "✗";
pub const SYM_SERVICE: &str = "⚙";

/// Starts every escape code; only [`Style`] writes them, and the width
/// helpers below skip them.
const ESC: char = '\x1b';

/// Colours text for one stream, or leaves it plain.
#[derive(Debug, Clone, Copy, Default)]
pub struct Style {
    on: bool,
}

impl Style {
    fn wrap(self, code: &str, x: &str) -> String {
        if !self.on || x.is_empty() {
            return x.to_owned();
        }
        format!("{ESC}[{code}m{x}{}", Self::reset())
    }

    /// The code that ends a colour [`Style::wrap`] began.
    const fn reset() -> &'static str {
        "\x1b[0m"
    }

    pub fn bold(self, x: &str) -> String {
        self.wrap("1", x)
    }
    pub fn dim(self, x: &str) -> String {
        self.wrap("2", x)
    }
    pub fn green(self, x: &str) -> String {
        self.wrap("32", x)
    }
    pub fn cyan(self, x: &str) -> String {
        self.wrap("36", x)
    }
    pub fn red(self, x: &str) -> String {
        self.wrap("31", x)
    }
    pub fn yellow(self, x: &str) -> String {
        self.wrap("33", x)
    }

    /// Back to the start of the line and erase it: the status line's
    /// reset. Written only when stderr is a terminal ([`Live`]).
    const fn clear_line() -> &'static str {
        "\r\x1b[2K"
    }
}

/// The status line steps share on a terminal. Both streams hold it, so
/// whatever either prints first erases the step it would otherwise land
/// beside.
struct Live {
    /// stderr is a terminal and `-v` wasn't given.
    on: Cell<bool>,
    /// A step is on screen, without its newline.
    shown: Cell<bool>,
    /// Where it is drawn: stderr.
    w: RefCell<Box<dyn Write>>,
    width: usize,
}

impl Live {
    #[cfg(test)]
    fn off() -> Self {
        Self {
            on: Cell::new(false),
            shown: Cell::new(false),
            w: RefCell::new(Box::new(io::sink())),
            width: 0,
        }
    }

    fn clear(&self) {
        if self.shown.replace(false) {
            let mut w = self.w.borrow_mut();
            let _ = write!(w, "{}", Style::clear_line());
            let _ = w.flush();
        }
    }

    /// Replaces the status line with `text`, cut to the terminal.
    fn draw(&self, text: &str) {
        let mut w = self.w.borrow_mut();
        let text = truncate(text, self.width.saturating_sub(3));
        let _ = write!(w, "{}  {text}", Style::clear_line());
        let _ = w.flush();
        self.shown.set(true);
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.clear();
    }
}

/// stdout or stderr, with its own colour decision.
pub struct Stream {
    w: Box<dyn Write>,
    pub style: Style,
    /// `-v`: lists whole, generation numbers, every step kept.
    pub verbose: bool,
    live: Rc<Live>,
}

impl Stream {
    /// Colour follows anstream's rules, the same ones clap uses: on for a
    /// terminal, off for pipes, `NO_COLOR` and `TERM=dumb`, forced on by
    /// `CLICOLOR_FORCE`.
    fn terminal<W: Write + IsTerminal + anstream::stream::RawStream + 'static>(
        w: W,
        live: Rc<Live>,
    ) -> Self {
        let colour = anstream::AutoStream::choice(&w) != anstream::ColorChoice::Never;
        Self {
            w: Box::new(w),
            style: Style { on: colour },
            verbose: false,
            live,
        }
    }

    /// Writes one indented line. A closed pipe (`kuiper list | head -1`) is not
    /// an error worth reporting, so write failures are dropped.
    pub fn line(&mut self, text: impl Display) {
        self.live.clear();
        let _ = writeln!(self.w, "  {text}");
    }

    /// A step: on the status line when there is one, else a line of its
    /// own.
    pub fn status(&mut self, text: impl Display) {
        if self.live.on.get() {
            self.live.draw(&text.to_string());
        } else {
            self.line(text);
        }
    }

    /// `↓ what  detail`, something fetched: a step.
    pub fn fetched(&mut self, what: &str, detail: &str) {
        let st = self.style;
        let detail = if detail.is_empty() {
            String::new()
        } else {
            format!("  {}", st.dim(detail))
        };
        self.status(format_args!("{} {what}{detail}", st.cyan(SYM_FETCH)));
    }

    /// A line that starts with its kind's symbol. Continuation lines are
    /// indented past the symbol, so a message of several lines stays one
    /// block.
    pub fn symbol(&mut self, sym: &str, msg: impl Display) {
        let msg = msg.to_string().replace('\n', "\n    ");
        self.line(format_args!("{sym} {msg}"));
    }

    pub fn blank(&mut self) {
        self.live.clear();
        let _ = writeln!(self.w);
    }

    /// A text block that already carries its own indentation (help).
    pub fn raw(&mut self, text: impl Display) {
        self.live.clear();
        let _ = write!(self.w, "{text}");
    }

    /// An `info`-style row: the key dim and padded to 11 columns. Empty
    /// values are skipped, as in nx 0.x.
    pub fn row(&mut self, key: &str, value: &str) {
        if !value.is_empty() {
            let key = self.style.dim(&pad(key, 11));
            self.line(format_args!("{key} {value}"));
        }
    }
}

/// Both streams.
pub struct Ui {
    /// Results.
    pub out: Stream,
    /// Progress, steps, warnings, errors.
    pub err: Stream,
}

impl Ui {
    /// The process's own stdout and stderr. Steps share a status line when
    /// stderr is a terminal that can erase one.
    pub fn new() -> Self {
        let stderr = io::stderr();
        let dumb = std::env::var_os("TERM").is_none_or(|t| t == "dumb");
        let live = Rc::new(Live {
            on: Cell::new(stderr.is_terminal() && !dumb),
            shown: Cell::new(false),
            w: RefCell::new(Box::new(io::stderr())),
            width: width(),
        });
        Self {
            out: Stream::terminal(io::stdout(), Rc::clone(&live)),
            err: Stream::terminal(stderr, live),
        }
    }

    /// `-v`: every step on a line of its own, lists whole, generation
    /// numbers in the results.
    pub fn set_verbose(&mut self, verbose: bool) {
        self.out.verbose = verbose;
        self.err.verbose = verbose;
        if verbose {
            self.err.live.clear();
            self.err.live.on.set(false);
        }
    }

    /// Uncoloured output into buffers, for tests.
    #[cfg(test)]
    pub fn plain(out: SharedBuf, err: SharedBuf) -> Self {
        let live = Rc::new(Live::off());
        Self {
            out: Stream {
                w: Box::new(out),
                style: Style::default(),
                verbose: false,
                live: Rc::clone(&live),
            },
            err: Stream {
                w: Box::new(err),
                style: Style::default(),
                verbose: false,
                live,
            },
        }
    }

    /// [`Ui::plain`] with a status line drawn into `err`, as on a terminal
    /// `width` columns wide.
    #[cfg(test)]
    pub fn live(out: SharedBuf, err: SharedBuf, width: usize) -> Self {
        let ui = Self::plain(out, err.clone());
        let live = Rc::new(Live {
            on: Cell::new(true),
            shown: Cell::new(false),
            w: RefCell::new(Box::new(err)),
            width,
        });
        Self {
            out: Stream {
                live: Rc::clone(&live),
                ..ui.out
            },
            err: Stream { live, ..ui.err },
        }
    }

    /// Announces something about to take a while: a step, replaced by the
    /// next one on a terminal.
    pub fn step(&mut self, msg: impl Display) {
        let sym = self.err.style.cyan(SYM_STEP);
        let msg = msg.to_string().replace('\n', "\n    ");
        self.err.status(format_args!("{sym} {msg}"));
    }

    /// Reports success, on stdout.
    pub fn done(&mut self, msg: impl Display) {
        let sym = self.out.style.green(SYM_DONE);
        self.out.symbol(&sym, msg);
    }

    /// Reports something odd that didn't stop the work.
    pub fn warn(&mut self, msg: impl Display) {
        let sym = self.err.style.yellow(SYM_WARN);
        self.err.symbol(&sym, msg);
    }

    /// Reports a failure as a block: `✗` headline, reasons, fixes.
    pub fn problem(&mut self, p: &Problem) {
        let sym = self.err.style.red(SYM_ERROR);
        self.block(&sym, p);
    }

    fn block(&mut self, sym: &str, p: &Problem) {
        let s = &mut self.err;
        let st = s.style;
        s.symbol(sym, &p.headline);
        for r in &p.reasons {
            s.line(format_args!("  {}", r.replace('\n', "\n    ")));
        }
        if !p.more.is_empty() {
            if s.verbose {
                for d in &p.more {
                    s.line(format_args!("    {}", st.dim(d)));
                }
            } else {
                s.line(format_args!(
                    "  {}",
                    st.dim(&format!("… {} more (-v shows them)", p.more.len()))
                ));
            }
        }
        if p.fixes.is_empty() {
            return;
        }
        if !p.reasons.is_empty() || !p.more.is_empty() {
            s.blank();
        }
        let w = p
            .fixes
            .iter()
            .map(|f| f.say.chars().count())
            .max()
            .unwrap_or(0);
        for f in &p.fixes {
            if f.say.is_empty() {
                s.line(format_args!("  {}", st.bold(&f.run)));
            } else {
                s.line(format_args!(
                    "  {}  {}",
                    st.dim(&pad(&f.say, w)),
                    st.bold(&f.run)
                ));
            }
        }
    }
}

/// A string's width on screen in columns, ignoring colour codes; wide
/// characters (CJK, most emoji) count two.
pub fn visible_len(s: &str) -> usize {
    let mut n = 0;
    let mut esc = false;
    for c in s.chars() {
        if esc {
            esc = !ends_escape(c);
        } else if c == ESC {
            esc = true;
        } else {
            n += unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        }
    }
    n
}

/// The final byte of a CSI escape code (`\x1b[1m`).
fn ends_escape(c: char) -> bool {
    ('@'..='~').contains(&c) && c != '['
}

/// Right-pads `s` with spaces to `w` visible columns.
pub fn pad(s: &str, w: usize) -> String {
    let n = visible_len(s);
    if n >= w {
        return s.to_owned();
    }
    format!("{s}{}", " ".repeat(w - n))
}

/// `plural(1, "package")` is "1 package", `plural(2, "match")` "2 matches".
pub fn plural(n: usize, word: &str) -> String {
    let suffix = match n {
        1 => "",
        _ if ["s", "x", "ch", "sh"].iter().any(|e| word.ends_with(e)) => "es",
        _ => "s",
    };
    format!("{n} {word}{suffix}")
}

/// Cuts text that may carry colour codes to `w` visible columns, with an
/// ellipsis, and resets the colour if the cut fell inside one.
pub fn truncate(s: &str, w: usize) -> String {
    if visible_len(s) <= w {
        return s.to_owned();
    }
    let (mut out, mut n, mut esc, mut coloured) = (String::new(), 0, false, false);
    for c in s.chars() {
        if esc {
            out.push(c);
            esc = !ends_escape(c);
            continue;
        }
        if c == ESC {
            (esc, coloured) = (true, true);
            out.push(c);
            continue;
        }
        let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        // One column stays for the ellipsis.
        if n + cw >= w {
            break;
        }
        out.push(c);
        n += cw;
    }
    out.push('…');
    if coloured {
        out.push_str(Style::reset());
    }
    out
}

/// The terminal's width, from `COLUMNS`, else 100 as in nx 0.x.
pub fn width() -> usize {
    std::env::var("COLUMNS")
        .ok()
        .and_then(|c| c.parse().ok())
        .filter(|&w| w > 20)
        .unwrap_or(100)
}

/// A cloneable in-memory writer for tests.
#[cfg(test)]
#[derive(Clone, Default)]
pub struct SharedBuf(std::rc::Rc<std::cell::RefCell<Vec<u8>>>);

#[cfg(test)]
impl SharedBuf {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.borrow()).into_owned()
    }
}

#[cfg(test)]
impl Write for SharedBuf {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_symbol_and_problem_in_plain_output() {
        let out = SharedBuf::default();
        let err = SharedBuf::default();
        let mut ui = Ui::plain(out.clone(), err.clone());
        ui.done("Generation 2");
        ui.problem(&Problem::new("could not install").reason("download failed"));
        assert_eq!(out.text(), "  ✓ Generation 2\n");
        assert_eq!(err.text(), "  ✗ could not install\n    download failed\n");
    }

    #[test]
    fn live_progress_clears_before_result() {
        let out = SharedBuf::default();
        let err = SharedBuf::default();
        let mut ui = Ui::live(out.clone(), err.clone(), 80);
        ui.step("Installing");
        ui.done("Generation 2");
        assert!(err.text().contains("  › Installing"));
        assert!(err.text().ends_with(Style::clear_line()));
        assert_eq!(out.text(), "  ✓ Generation 2\n");
    }
}
