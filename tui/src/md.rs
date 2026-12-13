//! Markdown rendering, code highlighting, diff colouring and width-aware wrapping.
use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthChar;

use crate::theme::{self, accent, dim};

fn cw(c: char) -> usize {
    c.width().unwrap_or(0)
}

/// Greedy word wrap of styled text. `first` and `rest` are prefixes for the first and later lines.
pub fn wrap(
    spans: &[Span<'static>],
    width: usize,
    first: Vec<Span<'static>>,
    rest: Vec<Span<'static>>,
) -> Vec<Line<'static>> {
    let pw = |p: &[Span]| {
        p.iter()
            .map(|s| s.content.chars().map(cw).sum::<usize>())
            .sum::<usize>()
    };
    let width = width.max(8);
    let mut chars: Vec<(char, Style)> = Vec::new();
    for s in spans {
        for c in s.content.chars() {
            chars.push((c, s.style));
        }
    }
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut cur: Vec<(char, Style)> = Vec::new();
    let mut cur_w = 0usize;
    let mut prefix = first;
    let mut avail = width.saturating_sub(pw(&prefix)).max(4);
    let flush = |cur: &mut Vec<(char, Style)>,
                 prefix: &mut Vec<Span<'static>>,
                 out: &mut Vec<Line<'static>>,
                 rest: &Vec<Span<'static>>| {
        let mut line: Vec<Span<'static>> = std::mem::take(prefix);
        let mut buf = String::new();
        let mut st: Option<Style> = None;
        while cur.last().map(|(c, _)| *c == ' ').unwrap_or(false) {
            cur.pop();
        }
        for (c, s) in cur.drain(..) {
            if st != Some(s) {
                if let Some(old) = st {
                    line.push(Span::styled(std::mem::take(&mut buf), old));
                }
                st = Some(s);
            }
            buf.push(c);
        }
        if let Some(old) = st {
            line.push(Span::styled(buf, old));
        }
        out.push(Line::from(line));
        *prefix = rest.clone();
    };
    let mut i = 0;
    while i < chars.len() {
        if chars[i].0 == '\n' {
            flush(&mut cur, &mut prefix, &mut out, &rest);
            cur_w = 0;
            avail = width.saturating_sub(pw(&prefix)).max(4);
            i += 1;
            continue;
        }
        if chars[i].0 == ' ' {
            if cur_w > 0 && cur_w < avail {
                cur.push(chars[i]);
                cur_w += 1;
            }
            i += 1;
            continue;
        }
        let start = i;
        let mut ww = 0;
        while i < chars.len() && chars[i].0 != ' ' && chars[i].0 != '\n' {
            ww += cw(chars[i].0);
            i += 1;
        }
        let word = &chars[start..i];
        if cur_w + ww > avail && cur_w > 0 {
            flush(&mut cur, &mut prefix, &mut out, &rest);
            cur_w = 0;
            avail = width.saturating_sub(pw(&prefix)).max(4);
        }
        if ww > avail {
            for &(c, s) in word {
                if cur_w + cw(c) > avail {
                    flush(&mut cur, &mut prefix, &mut out, &rest);
                    cur_w = 0;
                    avail = width.saturating_sub(pw(&prefix)).max(4);
                }
                cur.push((c, s));
                cur_w += cw(c);
            }
        } else {
            cur.extend_from_slice(word);
            cur_w += ww;
        }
    }
    if !cur.is_empty() || out.is_empty() {
        flush(&mut cur, &mut prefix, &mut out, &rest);
    }
    out
}

const KW: &[&str] = &[
    "fn",
    "let",
    "mut",
    "pub",
    "use",
    "mod",
    "impl",
    "struct",
    "enum",
    "trait",
    "match",
    "if",
    "else",
    "for",
    "while",
    "loop",
    "return",
    "self",
    "Self",
    "const",
    "static",
    "async",
    "await",
    "move",
    "where",
    "type",
    "in",
    "as",
    "break",
    "continue",
    "unsafe",
    "crate",
    "def",
    "class",
    "import",
    "from",
    "lambda",
    "with",
    "try",
    "except",
    "finally",
    "raise",
    "pass",
    "yield",
    "None",
    "True",
    "False",
    "not",
    "and",
    "or",
    "is",
    "elif",
    "global",
    "function",
    "var",
    "export",
    "default",
    "new",
    "this",
    "null",
    "undefined",
    "true",
    "false",
    "switch",
    "case",
    "then",
    "fi",
    "do",
    "done",
    "esac",
    "echo",
    "int",
    "char",
    "void",
    "package",
    "func",
    "go",
    "defer",
    "interface",
    "nil",
    "range",
];

pub fn highlight(lang: &str, line: &str) -> Vec<Span<'static>> {
    let lang = lang.to_lowercase();
    if lang == "diff" || lang == "patch" {
        return vec![diff_span(line)];
    }
    let hash_comment = matches!(
        lang.as_str(),
        "python" | "py" | "sh" | "bash" | "shell" | "toml" | "yaml" | "yml" | "zsh" | ""
    );
    let slash_comment = !matches!(
        lang.as_str(),
        "python" | "py" | "sh" | "bash" | "shell" | "toml" | "yaml" | "yml" | "zsh" | "json"
    );
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut i = 0;
    let plain = Style::default();
    let push = |out: &mut Vec<Span<'static>>, s: String, st: Style| out.push(Span::styled(s, st));
    while i < chars.len() {
        let c = chars[i];
        if (slash_comment && c == '/' && chars.get(i + 1) == Some(&'/'))
            || (hash_comment && c == '#' && !lang.is_empty())
        {
            push(&mut out, chars[i..].iter().collect(), theme::comment());
            break;
        }
        if c == '"' || c == '\'' || c == '`' {
            let q = c;
            let mut j = i + 1;
            while j < chars.len() && chars[j] != q {
                if chars[j] == '\\' {
                    j += 1;
                }
                j += 1;
            }
            // a lone ' in Rust is usually a lifetime
            if q == '\'' && (lang == "rust" || lang == "rs") && j >= chars.len() {
                push(&mut out, c.to_string(), plain);
                i += 1;
                continue;
            }
            let end = (j + 1).min(chars.len());
            push(&mut out, chars[i..end].iter().collect(), theme::string());
            i = end;
            continue;
        }
        if c.is_ascii_digit() {
            let mut j = i;
            while j < chars.len()
                && (chars[j].is_ascii_alphanumeric() || chars[j] == '.' || chars[j] == '_')
            {
                j += 1;
            }
            push(&mut out, chars[i..j].iter().collect(), theme::number());
            i = j;
            continue;
        }
        if c.is_alphabetic() || c == '_' {
            let mut j = i;
            while j < chars.len() && (chars[j].is_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            let word: String = chars[i..j].iter().collect();
            let st = if lang != "json" && KW.contains(&word.as_str()) {
                theme::keyword()
            } else if word
                .chars()
                .next()
                .map(|c| c.is_uppercase())
                .unwrap_or(false)
                && lang != "json"
            {
                theme::typename()
            } else if chars.get(j) == Some(&'(') {
                theme::function()
            } else {
                plain
            };
            push(&mut out, word, st);
            i = j;
            continue;
        }
        let mut j = i;
        while j < chars.len()
            && !(chars[j].is_alphanumeric() || chars[j] == '_' || "\"'`#/".contains(chars[j]))
        {
            j += 1;
        }
        if j == i {
            j = i + 1;
        }
        push(&mut out, chars[i..j].iter().collect(), plain);
        i = j;
    }
    out
}

pub fn diff_span(line: &str) -> Span<'static> {
    let st = if line.starts_with("+++")
        || line.starts_with("---")
        || line.starts_with("diff ")
        || line.starts_with("index ")
    {
        Style::default().add_modifier(Modifier::BOLD)
    } else if line.starts_with('+') {
        theme::added()
    } else if line.starts_with('-') {
        theme::removed()
    } else if line.starts_with("@@") {
        accent()
    } else {
        Style::default()
    };
    Span::styled(line.to_string(), st)
}

/// Render markdown into wrapped lines for the given width.
pub fn render(src: &str, width: usize) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TABLES);
    let parser = Parser::new_ext(src, opts);
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut style = Style::default();
    let mut stack: Vec<Style> = Vec::new();
    let mut lists: Vec<Option<u64>> = Vec::new();
    let mut prefix_first: Vec<Span<'static>> = Vec::new();
    let mut quote = 0usize;
    let mut code: Option<(String, Vec<String>)> = None;
    let mut heading = false;
    let mut row: Vec<String> = Vec::new();
    let mut cell = String::new();
    let mut in_table = false;
    let mut table_rows: Vec<Vec<String>> = Vec::new();

    macro_rules! flush_block {
        () => {
            if !spans.is_empty() {
                let indent = "  ".repeat(lists.len().saturating_sub(1)) + &"▎ ".repeat(quote);
                let ind_style = if quote > 0 { dim() } else { Style::default() };
                let first = if prefix_first.is_empty() {
                    vec![Span::styled(indent.clone(), ind_style)]
                } else {
                    let w: usize = prefix_first.iter().map(|s| s.content.chars().count()).sum();
                    let mut f = vec![Span::styled(indent.clone(), ind_style)];
                    f.extend(prefix_first.drain(..));
                    let _ = w;
                    f
                };
                let extra = first
                    .iter()
                    .map(|s| s.content.chars().count())
                    .sum::<usize>()
                    - indent.chars().count();
                let rest = vec![Span::styled(
                    format!("{}{}", indent, " ".repeat(extra)),
                    ind_style,
                )];
                out.extend(wrap(&spans, width, first, rest));
                spans.clear();
            }
        };
    }

    for ev in parser {
        match ev {
            Event::Start(tag) => match tag {
                Tag::Heading { level, .. } => {
                    flush_block!();
                    stack.push(style);
                    heading = true;
                    style = match level {
                        HeadingLevel::H1 => {
                            accent().add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
                        }
                        _ => accent().add_modifier(Modifier::BOLD),
                    };
                }
                Tag::Strong => {
                    stack.push(style);
                    style = style.add_modifier(Modifier::BOLD);
                }
                Tag::Emphasis => {
                    stack.push(style);
                    style = style.add_modifier(Modifier::ITALIC);
                }
                Tag::Strikethrough => {
                    stack.push(style);
                    style = style.add_modifier(Modifier::CROSSED_OUT);
                }
                Tag::Link { .. } => {
                    stack.push(style);
                    style = style.add_modifier(Modifier::UNDERLINED);
                }
                Tag::BlockQuote(_) => {
                    flush_block!();
                    quote += 1;
                }
                Tag::List(start) => {
                    flush_block!();
                    lists.push(start);
                }
                Tag::Item => {
                    flush_block!();
                    let marker = match lists.last_mut() {
                        Some(Some(n)) => {
                            let m = format!("{}. ", n);
                            *n += 1;
                            m
                        }
                        _ => "• ".to_string(),
                    };
                    prefix_first = vec![Span::styled(marker, accent())];
                }
                Tag::CodeBlock(kind) => {
                    flush_block!();
                    let lang = match kind {
                        CodeBlockKind::Fenced(l) => {
                            l.split_whitespace().next().unwrap_or("").to_string()
                        }
                        _ => String::new(),
                    };
                    code = Some((lang, Vec::new()));
                }
                Tag::Table(_) => {
                    flush_block!();
                    in_table = true;
                    table_rows.clear();
                }
                Tag::TableRow | Tag::TableHead => row.clear(),
                Tag::TableCell => cell.clear(),
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph => {
                    flush_block!();
                    if lists.is_empty() {
                        out.push(Line::default());
                    }
                }
                TagEnd::Heading(_) => {
                    flush_block!();
                    style = stack.pop().unwrap_or_default();
                    heading = false;
                    out.push(Line::default());
                }
                TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough | TagEnd::Link => {
                    style = stack.pop().unwrap_or_default();
                }
                TagEnd::BlockQuote(_) => {
                    flush_block!();
                    quote = quote.saturating_sub(1);
                }
                TagEnd::List(_) => {
                    flush_block!();
                    lists.pop();
                    if lists.is_empty() {
                        out.push(Line::default());
                    }
                }
                TagEnd::Item => flush_block!(),
                TagEnd::CodeBlock => {
                    if let Some((lang, lines)) = code.take() {
                        if !lang.is_empty() {
                            out.push(Line::from(Span::styled(format!("  ┌ {}", lang), dim())));
                        }
                        for l in lines {
                            let mut v = vec![Span::styled("  │ ", dim())];
                            let hl = highlight(&lang, &l);
                            let mut budget = width.saturating_sub(4).max(8);
                            for s in hl {
                                let mut t = String::new();
                                for c in s.content.chars() {
                                    if budget >= cw(c) {
                                        budget -= cw(c);
                                        t.push(c);
                                    }
                                }
                                v.push(Span::styled(t, s.style));
                            }
                            out.push(Line::from(v));
                        }
                        out.push(Line::default());
                    }
                }
                TagEnd::TableCell => row.push(std::mem::take(&mut cell)),
                TagEnd::TableHead | TagEnd::TableRow => table_rows.push(std::mem::take(&mut row)),
                TagEnd::Table => {
                    in_table = false;
                    let cols = table_rows.iter().map(|r| r.len()).max().unwrap_or(0);
                    let widths: Vec<usize> = (0..cols)
                        .map(|c| {
                            table_rows
                                .iter()
                                .map(|r| r.get(c).map(|s| s.chars().count()).unwrap_or(0))
                                .max()
                                .unwrap_or(0)
                        })
                        .collect();
                    for (n, r) in table_rows.iter().enumerate() {
                        let text: Vec<String> = (0..cols)
                            .map(|c| {
                                format!(
                                    "{:<w$}",
                                    r.get(c).cloned().unwrap_or_default(),
                                    w = widths[c]
                                )
                            })
                            .collect();
                        let st = if n == 0 {
                            Style::default().add_modifier(Modifier::BOLD)
                        } else {
                            Style::default()
                        };
                        let line = text.join(" │ ");
                        out.push(Line::from(Span::styled(
                            line.chars().take(width).collect::<String>(),
                            st,
                        )));
                        if n == 0 {
                            let rule: Vec<String> = widths.iter().map(|w| "─".repeat(*w)).collect();
                            out.push(Line::from(Span::styled(
                                rule.join("─┼─").chars().take(width).collect::<String>(),
                                dim(),
                            )));
                        }
                    }
                    out.push(Line::default());
                }
                _ => {}
            },
            Event::Text(t) => {
                if let Some((_, lines)) = code.as_mut() {
                    for l in t.trim_end_matches('\n').split('\n') {
                        lines.push(l.to_string());
                    }
                } else if in_table {
                    cell.push_str(&t);
                } else {
                    spans.push(Span::styled(t.to_string(), style));
                }
            }
            Event::Code(t) => {
                if in_table {
                    cell.push_str(&t);
                } else {
                    spans.push(Span::styled(t.to_string(), theme::inline_code()));
                }
            }
            Event::SoftBreak => spans.push(Span::styled(" ", style)),
            Event::HardBreak => spans.push(Span::styled("\n", style)),
            Event::Rule => {
                flush_block!();
                out.push(Line::from(Span::styled("─".repeat(width.min(60)), dim())));
            }
            _ => {}
        }
    }
    flush_block!();
    let _ = heading;
    while out
        .last()
        .map(|l| l.spans.is_empty() || l.width() == 0)
        .unwrap_or(false)
    {
        out.pop();
    }
    out
}

pub fn plain_wrap(text: &str, width: usize, style: Style) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    for l in text.split('\n') {
        out.extend(wrap(
            &[Span::styled(l.to_string(), style)],
            width,
            vec![],
            vec![],
        ));
    }
    out
}

#[allow(dead_code)]
pub fn color_of(c: Color) -> Style {
    Style::default().fg(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lines: &[Line]) -> Vec<String> {
        lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect()
    }

    #[test]
    fn wrap_respects_width_and_unicode() {
        let s = [Span::raw("alpha beta gamma delta 日本語テキスト")];
        for width in [10usize, 16, 40] {
            for l in wrap(&s, width, vec![], vec![]) {
                assert!(l.width() <= width.max(8), "{} > {}", l.width(), width);
            }
        }
    }

    #[test]
    fn markdown_blocks_render() {
        let out = text(&render(
            "# Title\n\nSome **bold** and `code`.\n\n- one\n- two\n\n```rust\nfn main() {}\n```\n",
            40,
        ));
        assert!(out.iter().any(|l| l == "Title"));
        assert!(out.iter().any(|l| l.contains("bold") && l.contains("code")));
        assert!(out.iter().any(|l| l.starts_with("• one")));
        assert!(out.iter().any(|l| l.contains("fn main() {}")));
    }

    #[test]
    fn code_is_highlighted_and_diff_is_coloured() {
        let spans = highlight("python", "def add(a): return \"x\"  # c");
        assert!(spans.len() > 4);
        assert!(spans.iter().any(|s| s.content.as_ref() == "def"));
        assert_eq!(diff_span("+new").content.as_ref(), "+new");
    }

    #[test]
    fn tiny_width_does_not_panic() {
        let _ = render("a very long paragraph without end", 1);
        let _ = wrap(
            &[Span::raw("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx")],
            1,
            vec![],
            vec![],
        );
    }
}
