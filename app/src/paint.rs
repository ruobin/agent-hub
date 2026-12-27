//! Colours for code, by its language.

use gpui_kit::component::Rope;
use gpui_kit::component::highlighter::{
    HighlightTheme, HighlightThemeStyle, LanguageRegistry, SyntaxHighlighter,
};
use gpui_kit::{HighlightStyle, SharedString};
use serde_json::{Map, json};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

pub type Styles = Vec<(Range<usize>, HighlightStyle)>;

/// Longer code stays plain, so that opening it does not make the window wait.
const MAX: usize = 60_000;

/// What gets a colour, and which on a light and on a dark background.
const PALETTE: [(&str, &str, &str); 8] = [
    ("keyword preproc tag variable.special", "#7a2fb8", "#d0a5ff"),
    ("function title constructor primary", "#1a56b8", "#8ab8ff"),
    ("string text.literal text.code.span link_uri", "#1c6630", "#a3d99a"),
    (
        "number boolean constant attribute string.escape string.regex string.special label",
        "#96430a",
        "#ffc07a",
    ),
    ("type enum variant link_text", "#00636b", "#72d5d0"),
    ("property", "#9c2560", "#ff9fc4"),
    ("comment comment_doc hint", "#5f5f6b", "#a9a9b4"),
    ("operator punctuation.special punctuation.list_marker", "#5f5f6b", "#b9b9c6"),
];

pub fn palette(dark: bool) -> HighlightThemeStyle {
    let mut syntax = Map::new();
    for (names, on_light, on_dark) in PALETTE {
        for name in names.split(' ') {
            let mut style = json!({ "color": if dark { on_dark } else { on_light } });
            match name {
                "title" => style["font_weight"] = json!(600),
                "comment" | "comment_doc" => style["font_style"] = json!("italic"),
                _ => {}
            }
            syntax.insert(name.into(), style);
        }
    }
    syntax.insert("emphasis".into(), json!({ "font_style": "italic" }));
    syntax.insert("emphasis.strong".into(), json!({ "font_weight": 700 }));
    serde_json::from_value(json!({ "syntax": syntax })).expect("the palette is well formed")
}

/// Other names that agents give to languages in their code blocks.
pub fn add_names() {
    let registry = LanguageRegistry::singleton();
    let same = [("bash", &["zsh", "shell", "console"][..]), ("tsx", &["jsx"]), ("json", &["json5", "jsonl"])];
    for (name, others) in same {
        if let Some(config) = registry.language(name) {
            for other in others {
                registry.register(other, &config);
            }
        }
    }
}

/// The language of a file, or of several if they share one.
pub fn language(paths: &str) -> Option<&'static str> {
    let of = |path: &str| {
        let name = path.rsplit('/').next().unwrap_or(path).to_lowercase();
        let end = name.rsplit('.').next().unwrap_or_default();
        Some(match end {
            "sh" | "bash" | "zsh" | "command" | "zshrc" | "bashrc" => "bash",
            "c" | "h" => "c",
            "cc" | "cpp" | "cxx" | "hpp" | "hh" => "cpp",
            "css" | "scss" => "css",
            "go" => "go",
            "html" | "htm" => "html",
            "java" => "java",
            "js" | "mjs" | "cjs" => "javascript",
            "json" | "jsonc" | "jsonl" => "json",
            "kt" | "kts" => "kotlin",
            "md" | "mdx" => "markdown",
            "php" => "php",
            "py" | "pyi" => "python",
            "rb" => "ruby",
            "rs" => "rust",
            "sql" => "sql",
            "swift" => "swift",
            "toml" => "toml",
            "ts" | "mts" | "cts" => "typescript",
            "tsx" | "jsx" => "tsx",
            "yaml" | "yml" => "yaml",
            _ => return None,
        })
    };
    let mut all = paths.split(", ").map(of);
    let first = all.next()??;
    all.all(|l| l == Some(first)).then_some(first)
}

/// The coloured parts of some code, in order and apart from each other.
fn styles(language: &str, code: &str, theme: &HighlightTheme) -> Styles {
    thread_local! {
        // Making one is slow: it reads the rules of its language.
        static KNOWN: RefCell<HashMap<String, SyntaxHighlighter>> = RefCell::new(HashMap::new());
    }
    if code.is_empty() || code.len() > MAX {
        return Vec::new();
    }
    KNOWN.with_borrow_mut(|known| {
        let one = known.entry(language.to_owned()).or_insert_with(|| SyntaxHighlighter::new(language));
        one.update(None, &Rope::from_str(code), None);
        let mut end = 0;
        let mut all = one.styles(&(0..code.len()), theme);
        all.retain(|(r, style)| {
            let good = r.start >= end && r.start < r.end && code.get(r.clone()).is_some();
            if good {
                end = r.end;
            }
            good && *style != HighlightStyle::default()
        });
        all
    })
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Side {
    Added,
    Removed,
    Same,
    /// Where a part of the file starts.
    Place,
}

#[derive(Clone)]
pub struct Line {
    pub side: Side,
    /// Without its sign.
    pub text: SharedString,
    pub styles: Styles,
}

/// The lines of a diff. The old and the new code are read apart, as each is whole only by itself.
fn diff(text: &str, language: Option<&str>, theme: &HighlightTheme) -> Vec<Line> {
    let side = |l: &str| match l.as_bytes().first() {
        Some(b'+') => Side::Added,
        Some(b'-') => Side::Removed,
        Some(b'@') => Side::Place,
        _ => Side::Same,
    };
    let mut lines: Vec<Line> = text
        .lines()
        .map(|l| {
            let side = side(l);
            let text = match side {
                Side::Place => l,
                Side::Same => l.strip_prefix(' ').unwrap_or(l),
                _ => &l[1..],
            };
            Line { side, text: SharedString::from(text.to_owned()), styles: Vec::new() }
        })
        .collect();
    let Some(language) = language else { return lines };
    for changed in [Side::Added, Side::Removed] {
        // This version of the code without its signs, and where in it each line starts.
        let mut code = String::new();
        let mut starts = Vec::new();
        for (i, l) in lines.iter().enumerate() {
            if l.side == changed || l.side == Side::Same {
                starts.push((i, code.len()));
                code.push_str(&l.text);
                code.push('\n');
            }
        }
        let all = styles(language, &code, theme);
        let mut from = 0;
        for (i, start) in starts {
            let line = &mut lines[i];
            // Lines that both versions have get their colours from the new one.
            if changed == Side::Removed && line.side == Side::Same {
                continue;
            }
            let end = start + line.text.len();
            from += all[from..].iter().take_while(|(r, _)| r.end <= start).count();
            for (r, style) in all[from..].iter().take_while(|(r, _)| r.start < end) {
                let part = r.start.max(start) - start..r.end.min(end) - start;
                if part.start < part.end {
                    line.styles.push((part, *style));
                }
            }
        }
    }
    lines
}

/// By whose they are: the text, the theme that gave the colours, and the result.
type Known<T> = RefCell<HashMap<String, (String, Arc<HighlightTheme>, T)>>;

/// Remembers the colours of what is on screen, since it is drawn again and again.
#[derive(Default)]
pub struct Painter {
    code: Known<Styles>,
    diffs: Known<Vec<Line>>,
}

impl Painter {
    pub fn clear(&self) {
        self.code.borrow_mut().clear();
        self.diffs.borrow_mut().clear();
    }

    /// `id` says whose code it is, so that a newer text takes the place of the old one.
    pub fn code(&self, id: String, language: &str, text: &str, theme: &Arc<HighlightTheme>) -> Styles {
        let mut all = self.code.borrow_mut();
        match all.get(&id) {
            Some((t, by, styles)) if t == text && Arc::ptr_eq(by, theme) => styles.clone(),
            _ => {
                let new = styles(language, text, theme);
                all.insert(id, (text.to_owned(), theme.clone(), new.clone()));
                new
            }
        }
    }

    pub fn diff(&self, id: &str, paths: &str, text: &str, theme: &Arc<HighlightTheme>) -> Vec<Line> {
        let mut all = self.diffs.borrow_mut();
        match all.get(id) {
            Some((t, by, lines)) if t == text && Arc::ptr_eq(by, theme) => lines.clone(),
            _ => {
                let new = diff(text, language(paths), theme);
                all.insert(id.to_owned(), (text.to_owned(), theme.clone(), new.clone()));
                new
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part<'a>(text: &'a str, styles: &Styles, what: &str) -> Option<&'a str> {
        let at = text.find(what)?;
        styles.iter().find(|(r, s)| r.contains(&at) && s.color.is_some()).map(|(r, _)| &text[r.clone()])
    }

    #[test]
    fn the_language_of_a_file() {
        assert_eq!(language("/w/src/a.rs"), Some("rust"));
        assert_eq!(language("/w/a.ts, /w/b.ts"), Some("typescript"));
        assert_eq!(language("/w/a.ts, /w/b.py"), None);
        assert_eq!(language("/w/LICENSE"), None);
        assert_eq!(language(""), None);
    }

    #[test]
    fn every_language_has_its_grammar() {
        add_names();
        let names = "bash c cpp css diff go html java javascript json kotlin markdown php python ruby rust sql swift \
                     toml typescript tsx yaml zsh shell console jsx jsonl";
        for name in names.split_whitespace() {
            assert!(LanguageRegistry::singleton().language(name).is_some_and(|c| c.has_grammar()), "{name}");
        }
    }

    #[test]
    fn a_changed_line_has_the_colours_of_its_code() {
        let theme = HighlightTheme::default_dark();
        // The quote that the old line opens must not reach the new one.
        let text = "@@ -1,2 +1,2 @@\n fn a() {\n-    let é = \"x;\n+    let é = \"y\";\n }";
        let lines = diff(text, Some("rust"), &theme);
        let sides: Vec<_> = lines.iter().map(|l| l.side).collect();
        assert_eq!(sides, [Side::Place, Side::Same, Side::Removed, Side::Added, Side::Same]);
        assert_eq!(part(&lines[1].text, &lines[1].styles, "fn"), Some("fn"));
        assert_eq!(part(&lines[3].text, &lines[3].styles, "let"), Some("let"));
        assert_eq!(part(&lines[3].text, &lines[3].styles, "\"y"), Some("\"y\""));
        assert!(lines[0].styles.is_empty());
        for l in &lines {
            assert!(l.styles.iter().all(|(r, _)| l.text.get(r.clone()).is_some()), "{l:?}", l = l.text);
        }
    }

    #[test]
    fn the_signs_go_and_the_rest_stays() {
        let text = "@@ -1 +1 @@\n+- title\n-\n same\n\\ No newline";
        let all = diff(text, None, &HighlightTheme::default_dark());
        let all: Vec<_> = all.iter().map(|l| l.text.as_ref()).collect();
        assert_eq!(all, ["@@ -1 +1 @@", "- title", "", "same", "\\ No newline"]);
    }

    #[test]
    fn colours_can_be_read_on_every_background() {
        let light = |hex: &str| {
            let part = |i: usize| {
                let c = f64::from(u8::from_str_radix(&hex[i..i + 2], 16).unwrap()) / 255.;
                if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * part(1) + 0.7152 * part(3) + 0.0722 * part(5) + 0.05
        };
        // The window, raised rows, and the tints of added and removed lines, as in `ui.rs`.
        for (names, on_light, on_dark) in PALETTE {
            for back in ["#ffffff", "#f7f7f9", "#e6effc", "#fdeee1"] {
                assert!(light(back) / light(on_light) >= 4.5, "{names} on {back}");
            }
            for back in ["#1b1b1e", "#2c2c32", "#1d2c40", "#3a271d"] {
                assert!(light(on_dark) / light(back) >= 4.5, "{names} on {back}");
            }
        }
        let keyword = |dark| palette(dark).syntax.style("keyword").unwrap().color;
        assert!(keyword(true).is_some() && keyword(true) != keyword(false));
    }

    #[test]
    fn colours_stay_in_order_and_long_code_stays_plain() {
        let theme = HighlightTheme::default_light();
        let text = "cat > é.txt <<'E'\nif x; then echo \"$HOME\" # no\nE\ngit commit -m \"a b\" && ls | wc";
        let all = styles("bash", text, &theme);
        assert!(!all.is_empty());
        assert!(all.windows(2).all(|w| w[0].0.end <= w[1].0.start));
        assert!(styles("bash", &"ls\n".repeat(MAX), &theme).is_empty());
        assert!(styles("no such language", "let a", &theme).is_empty());
    }
}
