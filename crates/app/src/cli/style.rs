//! Colour for help text in a terminal: plain ANSI codes, no dependency.
//! Text is marked up with tags that [`paint`] turns into codes, or drops
//! when the output isn't a terminal (a pipe, a file), `NO_COLOR` is set, or
//! `TERM` is `dumb`.

use std::ffi::OsStr;
use std::io::IsTerminal;

/// The tags and their codes: `{h}` a heading (bold green), `{f}` a flag or
/// command (bold cyan), `{p}` a placeholder (cyan), `{d}` a note (dim),
/// `{b}` bold, `{r}` back to plain.
const TAGS: [(&str, &str); 6] = [("{h}", "\x1b[1;32m"), ("{f}", "\x1b[1;36m"), ("{p}", "\x1b[36m"), ("{d}", "\x1b[2m"), ("{b}", "\x1b[1m"), ("{r}", "\x1b[0m")];

/// `marked` with its tags as colour codes, or without them.
pub fn paint(marked: &str, colour: bool) -> String {
    TAGS.iter().fold(marked.to_string(), |s, (tag, code)| s.replace(tag, if colour { code } else { "" }))
}

/// Whether to colour: only on a terminal, not with `NO_COLOR` set to
/// anything but empty (no-color.org), and not on a `dumb` terminal.
pub fn wanted(terminal: bool, no_color: Option<&OsStr>, term: Option<&OsStr>) -> bool {
    terminal && no_color.is_none_or(OsStr::is_empty) && term.is_none_or(|t| t != "dumb")
}

/// Whether stdout gets colour; on Windows it also turns the console's ANSI
/// handling on, and stays plain when that fails (an old console).
pub fn stdout_colour() -> bool {
    let no_color = std::env::var_os("NO_COLOR");
    let term = std::env::var_os("TERM");
    wanted(std::io::stdout().is_terminal(), no_color.as_deref(), term.as_deref()) && ansi_on()
}

#[cfg(windows)]
fn ansi_on() -> bool {
    use windows_sys::Win32::System::Console::{ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle, STD_OUTPUT_HANDLE, SetConsoleMode};
    // SAFETY: the handle is the process's own stdout; GetConsoleMode writes
    // the mode it is given and fails when stdout isn't a console (checked).
    #[allow(unsafe_code)]
    unsafe {
        let h = GetStdHandle(STD_OUTPUT_HANDLE);
        let mut mode = 0;
        GetConsoleMode(h, &mut mode) != 0
            && (mode & ENABLE_VIRTUAL_TERMINAL_PROCESSING != 0 || SetConsoleMode(h, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) != 0)
    }
}

#[cfg(not(windows))]
fn ansi_on() -> bool {
    true
}

/// `s` without the colour codes [`paint`] puts in.
#[cfg(test)]
pub fn strip(s: &str) -> String {
    TAGS.iter().fold(s.to_string(), |s, (_, code)| s.replace(code, ""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colour_only_on_a_terminal_without_no_color() {
        let os = |s: &'static str| Some(OsStr::new(s));
        assert!(wanted(true, None, None));
        assert!(wanted(true, None, os("xterm-256color")));
        // An empty NO_COLOR doesn't count (no-color.org).
        assert!(wanted(true, os(""), None));
        assert!(!wanted(false, None, None), "a pipe or a file gets plain text");
        assert!(!wanted(true, os("1"), None));
        assert!(!wanted(true, None, os("dumb")));
    }

    #[test]
    fn paint_puts_codes_in_or_takes_the_tags_out() {
        let marked = "{h}Usage:{r} {f}-c{r} {p}<NAME>{r} {d}note{r} {b}dbr{r}";
        assert_eq!(paint(marked, false), "Usage: -c <NAME> note dbr");
        let coloured = paint(marked, true);
        assert!(coloured.starts_with("\x1b[1;32mUsage:\x1b[0m"));
        assert!(!coloured.contains('{'));
        assert_eq!(strip(&coloured), paint(marked, false));
    }
}
