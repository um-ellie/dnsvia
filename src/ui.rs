//! Terminal output: one small, consistent visual language.
//!
//! Headings are bold with a quiet rule under them, sections are dim
//! capitals, keys are dim and aligned, and only the result lines
//! carry colour. No framework, no dependencies: a handful of ANSI
//! codes, and only when the stream is a terminal, `NO_COLOR` is
//! unset, and `TERM` is not `dumb`. Piped output stays plain text
//! with the same layout. External text (tool stderr, interface
//! names, file contents) is stripped of control characters before
//! printing, so nothing can inject terminal escape sequences.

use std::io::IsTerminal;

pub fn sanitize(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect()
}

fn color_enabled(stderr: bool) -> bool {
    let terminal = if stderr {
        std::io::stderr().is_terminal()
    } else {
        std::io::stdout().is_terminal()
    };
    terminal
        && std::env::var_os("NO_COLOR").is_none()
        && std::env::var("TERM").map_or(true, |t| t != "dumb")
}

fn paint(code: &str, text: &str, stderr: bool) -> String {
    if color_enabled(stderr) {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

pub fn bold(t: &str) -> String {
    paint("1", &sanitize(t), false)
}

pub fn dim(t: &str) -> String {
    paint("2", &sanitize(t), false)
}

fn accent(t: &str) -> String {
    paint("36", t, false)
}

/// `dnsvia status` with a quiet rule under it.
pub fn heading(t: &str) {
    let title = sanitize(t);
    println!("{}", bold(&title));
    println!("{}", accent(&"─".repeat(title.chars().count().min(56))));
}

/// A dim capitalised group label inside a longer report.
pub fn section(t: &str) {
    println!();
    println!("  {}", paint("1;2", &sanitize(t).to_uppercase(), false));
}

pub fn blank() {
    println!();
}

pub fn ok_mark() -> String {
    paint("32", "✔", false)
}

pub fn warn_mark() -> String {
    paint("33", "!", false)
}

pub fn active_dot() -> String {
    paint("32", "●", false)
}

pub fn inactive_dot() -> String {
    dim("○")
}

pub fn ok(msg: &str) {
    println!("  {} {}", paint("32", "✔", false), bold(msg));
}

pub fn step(msg: &str) {
    println!("  {} {}", accent("›"), dim(msg));
}

pub fn warn(msg: &str) {
    println!("  {} {}", paint("33", "!", false), sanitize(msg));
}

pub fn error(msg: &str) {
    eprintln!("{} {}", paint("31", "✘", true), sanitize(msg));
}

/// A quiet footnote line.
pub fn note(msg: &str) {
    println!("  {}", dim(msg));
}

const KEY_WIDTH: usize = 14;

#[cfg(test)]
fn format_field(key: &str, value: &str) -> String {
    format!("  {:<KEY_WIDTH$} {}", key, value)
}

/// Aligned `key  value` line, the workhorse of status/doctor output.
pub fn field(key: &str, value: &str) {
    println!(
        "  {} {}",
        dim(&format!("{key:<KEY_WIDTH$}")),
        sanitize(value)
    );
}

/// Like `field`, for the one value the eye should land on first.
pub fn field_strong(key: &str, value: &str) {
    println!("  {} {}", dim(&format!("{key:<KEY_WIDTH$}")), bold(value));
}

/// Ten-cell latency bar. The scale is roughly logarithmic, so the
/// difference between 30 ms and 100 ms is visible and a 2 s timeout
/// does not flatten everything else.
pub fn latency_bar(ms: u128) -> String {
    const STEPS: [u128; 9] = [10, 25, 50, 75, 100, 150, 200, 300, 500];
    let filled = 1 + STEPS.iter().filter(|step| ms > **step).count();
    let filled = filled.min(10);
    format!("{}{}", "█".repeat(filled), "░".repeat(10 - filled))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_escape_sequences() {
        assert_eq!(sanitize("a\x1b[31mred\x07b"), "a[31mredb");
        assert_eq!(sanitize("line\nnext"), "line\nnext");
    }

    #[test]
    fn fields_align() {
        assert_eq!(
            format_field("backend", "openresolv"),
            "  backend        openresolv"
        );
        assert_eq!(
            format_field("before dnsvia", "1.1.1.1"),
            "  before dnsvia  1.1.1.1"
        );
    }

    #[test]
    fn latency_bar_scales() {
        assert_eq!(latency_bar(5).chars().filter(|c| *c == '█').count(), 1);
        assert_eq!(latency_bar(34).chars().filter(|c| *c == '█').count(), 3);
        assert_eq!(latency_bar(102).chars().filter(|c| *c == '█').count(), 6);
        assert_eq!(latency_bar(2000).chars().filter(|c| *c == '█').count(), 10);
        assert_eq!(latency_bar(34).chars().count(), 10);
    }
}
