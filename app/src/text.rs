//! Turns what agents and commands print into something to show.

/// Removes terminal control codes, and keeps only what a line showed last.
pub fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut line = 0;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                // Titles and links, which end with a bell or with an escape and a backslash.
                Some(']' | 'P' | '_' | '^') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                Some('(' | ')') => {
                    chars.next();
                }
                _ => {}
            },
            // Progress bars go back to the start of the line and write over it.
            '\r' if chars.peek().is_some_and(|c| !matches!(c, '\n' | '\r')) => out.truncate(line),
            '\n' => {
                out.push('\n');
                line = out.len();
            }
            '\t' => out.push_str("    "),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Text the user decides about. Keeps all of it, and shows what would otherwise hide or reorder a part.
pub fn exact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let hidden = matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}');
        match c {
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            c if hidden || c.is_control() => out.extend(c.escape_unicode()),
            c => out.push(c),
        }
    }
    out
}

/// What is left of a text once the prompt at its start was sent.
pub fn rest(text: &str, sent: &str) -> String {
    text.trim_start().strip_prefix(sent).unwrap_or(text).trim_start().to_owned()
}

/// The last `max` lines, and how many came before.
pub fn last_lines(text: &str, max: usize) -> (&str, usize) {
    let text = text.trim_end_matches('\n');
    let count = text.lines().count();
    if count <= max {
        return (text, 0);
    }
    let cut = text.match_indices('\n').nth(count - max - 1).map_or(0, |(i, _)| i + 1);
    (&text[cut..], count - max)
}

/// Added and removed lines of a diff.
pub fn changes(diff: &str) -> (usize, usize) {
    let count = |sign: char, header: &str| {
        diff.lines().filter(|l| l.starts_with(sign) && !l.starts_with(header)).count()
    };
    (count('+', "+++ "), count('-', "--- "))
}

/// A path as seen from the thread's folder.
pub fn short_path(path: &str, cwd: &str) -> String {
    let short = |p: &str| p.strip_prefix(cwd).and_then(|p| p.strip_prefix('/')).unwrap_or(p).to_owned();
    path.split(", ").map(short).collect::<Vec<_>>().join(", ")
}

/// How long something takes, in its two largest units.
pub fn span(seconds: i64) -> String {
    let minutes = (seconds.max(0) + 59) / 60;
    match (minutes / 1440, minutes / 60 % 24, minutes % 60) {
        (0, 0, m) => format!("{m} min"),
        (0, h, m) => format!("{h} h {m} min"),
        (d, h, _) => format!("{d} d {h} h"),
    }
}

/// How long ago something was, in words.
pub fn ago(now: i64, at: i64) -> String {
    let some = |n: i64, unit: &str| format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" });
    match now.saturating_sub(at) {
        _ if at <= 0 => "at an unknown time".into(),
        ..60 => "just now".into(),
        s @ ..3600 => some(s / 60, "minute"),
        s @ ..86_400 => some(s / 3600, "hour"),
        s @ ..5_184_000 => some(s / 86_400, "day"),
        s => some(s / 2_592_000, "month"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_codes_go_and_text_stays() {
        assert_eq!(plain("\u{1b}[1;32mok\u{1b}[0m é\r\n\u{1b}]0;title\u{7}next"), "ok é\nnext");
        assert_eq!(plain("a\n10%\r50%\r100%\nb"), "a\n100%\nb");
        assert_eq!(plain("\u{1b}]8;;https://x\u{1b}\\link\u{1b}]8;;\u{1b}\\"), "link");
        assert_eq!(plain("a\tb\u{8}\u{0}"), "a    b");
        // Cut off in the middle of a code.
        assert_eq!(plain("x\u{1b}["), "x");
        assert_eq!(plain("x\u{1b}"), "x");
    }

    #[test]
    fn nothing_hides_in_what_the_user_allows() {
        assert_eq!(exact("rm -rf ~\rls"), "rm -rf ~\\u{d}ls");
        assert_eq!(exact("ls\u{1b}[8m; rm x"), "ls\\u{1b}[8m; rm x");
        assert_eq!(exact("a\u{202e}b\u{200b}c\nd é"), "a\\u{202e}b\\u{200b}c\nd é");
    }

    #[test]
    fn what_was_written_after_sending_stays() {
        assert_eq!(rest(" fix it \n", "fix it"), "");
        assert_eq!(rest("fix it\nand that", "fix it"), "and that");
        assert_eq!(rest("something else", "fix it"), "something else");
    }

    #[test]
    fn the_last_lines() {
        assert_eq!(last_lines("a\nb\nc\n", 2), ("b\nc", 1));
        assert_eq!(last_lines("a\nb", 2), ("a\nb", 0));
        assert_eq!(last_lines("", 2), ("", 0));
    }

    #[test]
    fn changed_lines_and_paths() {
        assert_eq!(changes("--- a/x\n+++ b/x\n@@ -1 +1,2 @@\n-a\n+b\n+c\n d"), (2, 1));
        assert_eq!(short_path("/w/src/a.rs, /other/b", "/w"), "src/a.rs, /other/b");
        assert_eq!(short_path("/work/a", "/w"), "/work/a");
    }
}
