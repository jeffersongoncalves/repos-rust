//! Terminal output shaped like Laravel's console components (INFO/WARN/ERROR
//! lines, tasks, two-column details), Symfony's table and progress bar, so
//! `repos` prints what the PHP version printed. Colours only on a terminal, and
//! never with NO_COLOR (`--ansi` / `--no-ansi` force them on/off).

use std::cell::Cell;
use std::io::{IsTerminal, Write};

pub struct Out {
    color: bool,
    width: usize,
    /// Trailing newlines written so far (Laravel's newLinesWritten): a
    /// component adds only the blank lines needed for one empty line above it.
    newlines: Cell<usize>,
}

const RESET: &str = "\x1b[0m";

const TAGS: [(&str, &str); 6] = [
    ("<comment>", "\x1b[33m"),
    ("</comment>", RESET),
    ("<fg=green>", "\x1b[32m"),
    ("<fg=red>", "\x1b[31m"),
    ("<fg=gray>", "\x1b[90m"),
    ("</>", RESET),
];

impl Out {
    pub fn new(force_color: Option<bool>) -> Self {
        let color = match force_color {
            Some(forced) => {
                if forced {
                    enable_ansi();
                }
                forced
            }
            None => {
                std::io::stdout().is_terminal()
                    && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
                    && enable_ansi()
            }
        };
        let width = std::env::var("COLUMNS")
            .ok()
            .and_then(|c| c.parse().ok())
            .or_else(|| terminal_size::terminal_size().map(|(w, _)| w.0 as usize))
            .unwrap_or(80);
        Self {
            color,
            width,
            newlines: Cell::new(1),
        }
    }

    fn paint(&self, code: &str, s: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{s}{RESET}")
        } else {
            s.to_string()
        }
    }

    /// Render `<comment>` and `<fg=...>` highlights.
    fn markup(&self, s: &str) -> String {
        TAGS.iter().fold(s.to_string(), |s, (tag, code)| {
            s.replace(tag, if self.color { code } else { "" })
        })
    }

    /// `$this->line()`.
    pub fn line(&self, message: &str) {
        println!("{}", self.markup(message));
        self.newlines.set(1);
    }

    /// `$this->newLine($count)`.
    pub fn newline(&self, count: usize) {
        print!("{}", "\n".repeat(count));
        self.newlines.set(self.newlines.get() + count);
    }

    fn component(&self, label: &str, code: &str, message: &str) {
        let mut message = message.to_string();
        if !message.ends_with(['.', '?', '!', ':']) {
            message.push('.');
        }
        println!(
            "{}  {} {}\n",
            "\n".repeat(2usize.saturating_sub(self.newlines.get())),
            self.paint(code, &format!(" {label} ")),
            self.markup(&message)
        );
        self.newlines.set(2);
    }

    pub fn info(&self, message: &str) {
        self.component("INFO", "44;37", message);
    }

    pub fn warn(&self, message: &str) {
        self.component("WARN", "43;30", message);
    }

    pub fn error(&self, message: &str) {
        self.component("ERROR", "41;37", message);
    }

    /// `components->twoColumnDetail()`: `  first ....... second`.
    pub fn two_column(&self, first: &str, second: &str) {
        let first = first.strip_suffix(['.', '?', '!', ':']).unwrap_or(first);
        let room = self.width.min(150).saturating_sub(4);
        let dots = room.saturating_sub(len(first) + len(&plain(second)) + 2);
        self.line(&format!(
            "  {first} <fg=gray>{}</> {second}",
            ".".repeat(dots.max(1))
        ));
    }

    /// `components->task()`: `  description ...... 12.34ms DONE` (or FAIL).
    pub fn task(&self, description: &str, f: impl FnOnce() -> bool) -> bool {
        let description = description
            .strip_suffix(['.', '?', '!', ':'])
            .unwrap_or(description);
        print!("  {} ", self.markup(description));
        let _ = std::io::stdout().flush();
        let start = std::time::Instant::now();
        let ok = f();
        let time = format!(" {}", run_time(start.elapsed()));
        let dots = self
            .width
            .min(150)
            .saturating_sub(len(&plain(description)) + len(&time) + 10);
        let status = if ok {
            self.paint("1;32", "DONE")
        } else {
            self.paint("1;31", "FAIL")
        };
        println!(
            "{}{} {status}",
            self.paint("90", &".".repeat(dots)),
            self.paint("90", &time)
        );
        self.newlines.set(1);
        ok
    }

    /// Symfony console table, default style; `<fg=...>` markup in cells
    /// doesn't count towards the column width.
    pub fn table(&self, headers: &[&str], rows: &[Vec<String>]) {
        let widths: Vec<usize> = (0..headers.len())
            .map(|i| {
                rows.iter()
                    .map(|r| len(&plain(&r[i])))
                    .chain([len(headers[i])])
                    .max()
                    .unwrap_or(0)
            })
            .collect();
        let border = widths.iter().fold("+".to_string(), |acc, w| {
            format!("{acc}{}+", "-".repeat(w + 2))
        });
        let row = |cells: Vec<String>, header: bool| {
            cells
                .iter()
                .zip(&widths)
                .fold("|".to_string(), |acc, (cell, w)| {
                    let pad = " ".repeat(w - len(&plain(cell)));
                    let cell = if header {
                        self.paint("32", cell)
                    } else {
                        self.markup(cell)
                    };
                    format!("{acc} {cell}{pad} |")
                })
        };
        println!("{border}");
        println!(
            "{}",
            row(headers.iter().map(|h| h.to_string()).collect(), true)
        );
        println!("{border}");
        for r in rows {
            println!("{}", row(r.clone(), false));
        }
        println!("{border}");
        self.newlines.set(1);
    }

    /// `renderTable()`: the table, or an info line when there are no rows.
    pub fn render_table(&self, headers: &[&str], rows: &[Vec<String>]) {
        if rows.is_empty() {
            self.info("No results found.");
        } else {
            self.table(headers, rows);
        }
    }

    pub fn progress(&self, max: usize) -> Progress<'_> {
        let progress = Progress {
            out: self,
            max,
            current: 0,
        };
        progress.draw();
        progress
    }
}

/// Symfony's progress bar as SymfonyStyle configures it
/// (` 3/10 [▓▓▓▓▓▓▓▓░░░░░░░░░░░░░░░░░░░░]  30%`).
pub struct Progress<'a> {
    out: &'a Out,
    max: usize,
    current: usize,
}

impl Progress<'_> {
    pub fn advance(&mut self) {
        let before = self.period();
        self.current += 1;
        // Without ANSI codes the bar can't redraw in place: one line per 10%.
        if self.out.color || self.period() != before || self.current == self.max {
            self.draw();
        }
    }

    fn period(&self) -> usize {
        self.current / (self.max / 10).max(1)
    }

    fn draw(&self) {
        let prefix = match (self.current > 0, self.out.color) {
            (false, _) => "",
            (true, true) => "\x1b[1G\x1b[2K",
            (true, false) => "\n",
        };
        print!("{prefix}{}", self.render());
        let _ = std::io::stdout().flush();
        self.out.newlines.set(0);
    }

    fn render(&self) -> String {
        let windows =
            cfg!(windows) && std::env::var("TERM_PROGRAM").ok().as_deref() != Some("Hyper");
        let (full, empty, head) = if windows {
            ("=", "-", ">")
        } else {
            ("▓", "░", "")
        };
        let width = 28;
        let percent = if self.max == 0 {
            0.0
        } else {
            self.current as f64 / self.max as f64
        };
        let complete = (percent * width as f64).floor() as usize;
        let mut bar = full.repeat(complete);
        if complete < width {
            bar.push_str(head);
            bar.push_str(&empty.repeat(width - complete - len(head)));
        }
        if self.max == 0 {
            return format!(" {} [{bar}]", self.current);
        }
        let step = self.max.to_string().len();
        format!(
            " {:>step$}/{} [{bar}] {:>3}%",
            self.current,
            self.max,
            (percent * 100.0).floor() as usize
        )
    }
}

/// Laravel's runTimeForHumans: `12.34ms`, or `2s`, `1m 5s` past a second.
fn run_time(elapsed: std::time::Duration) -> String {
    let ms = elapsed.as_secs_f64() * 1000.0;
    if ms <= 1000.0 {
        return format!("{ms:.2}ms");
    }
    let secs = elapsed.as_secs();
    let parts = [(secs / 3600, "h"), (secs / 60 % 60, "m"), (secs % 60, "s")];
    parts
        .iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, unit)| format!("{n}{unit}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Text without its markup tags, for width calculations.
pub fn plain(s: &str) -> String {
    TAGS.iter()
        .fold(s.to_string(), |s, (tag, _)| s.replace(tag, ""))
}

fn len(s: &str) -> usize {
    s.chars().count()
}

/// Colours need virtual-terminal processing on the Windows console.
#[cfg(windows)]
fn enable_ansi() -> bool {
    use windows_sys::Win32::System::Console::{
        ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle, STD_OUTPUT_HANDLE,
        SetConsoleMode,
    };
    // SAFETY: plain console API calls on this process's own stdout handle.
    unsafe {
        let handle = GetStdHandle(STD_OUTPUT_HANDLE);
        let mut mode = 0;
        GetConsoleMode(handle, &mut mode) != 0
            && SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) != 0
    }
}

#[cfg(not(windows))]
fn enable_ansi() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_bar_renders_like_symfony() {
        let out = Out {
            color: false,
            width: 80,
            newlines: Cell::new(1),
        };
        let p = Progress {
            out: &out,
            max: 10,
            current: 3,
        };
        let line = p.render();
        assert!(line.starts_with("  3/10 ["), "{line}");
        assert!(line.ends_with("]  30%"), "{line}");
    }

    #[test]
    fn run_time_reads_like_laravel() {
        use std::time::Duration;
        assert_eq!(run_time(Duration::from_micros(12_345)), "12.35ms");
        assert_eq!(run_time(Duration::from_millis(65_200)), "1m 5s");
    }

    #[test]
    fn plain_strips_markup() {
        assert_eq!(plain("<fg=red>invalid (x)</>"), "invalid (x)");
    }
}
