use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextStats {
    pub words: usize,
    pub chars: usize,
    pub reading_minutes: usize,
}

impl TextStats {
    pub fn format_compact(&self) -> String {
        if self.words == 0 {
            format!("0 sł. · {} zn.", self.chars)
        } else {
            format!(
                "{} sł. · {} zn. · ~{} min",
                self.words, self.chars, self.reading_minutes
            )
        }
    }
}

pub fn compute_text_stats(body: &str) -> TextStats {
    let words = body.split_whitespace().count();
    let chars = body.chars().count();
    let reading_minutes = if words == 0 { 0 } else { words.div_ceil(200) };
    TextStats {
        words,
        chars,
        reading_minutes,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteTemplate {
    Blank,
    Daily,
    Checklist,
    Technical,
}

impl NoteTemplate {
    pub fn build(self, date_iso: &str) -> (String, Vec<String>, String) {
        match self {
            NoteTemplate::Blank => ("Nowa notatka".into(), Vec::new(), String::new()),
            NoteTemplate::Daily => (
                date_iso.to_string(),
                vec!["daily".into()],
                format!("# {date_iso}\n\n## Zadania\n- [ ] \n\n## Notatki\n"),
            ),
            NoteTemplate::Checklist => (
                "Lista zadań".into(),
                vec!["todo".into()],
                "# Lista zadań\n\n- [ ] \n".into(),
            ),
            NoteTemplate::Technical => (
                "Notatka techniczna".into(),
                vec!["tech".into()],
                "# Problem / Temat\n\n## Objawy i kontekst\n- \n\n## Rozwiązanie\n- \n\n## Komendy\n```fish\n\n```\n\n## Powiązane\n- [[]]\n".into(),
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutlineItem {
    pub level: u8,
    pub title: String,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BacklinkEntry {
    pub id: Uuid,
    pub title: String,
    pub snippet: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkdownBlock {
    Heading {
        level: u8,
        text: String,
    },
    Paragraph {
        text: String,
    },
    Bullet {
        text: String,
    },
    Task {
        text: String,
        checked: bool,
        line_index: usize,
    },
    Quote {
        text: String,
    },
    CodeBlock {
        lang: String,
        code: String,
    },
    WikiLink {
        target: String,
        label: String,
    },
    HorizontalRule,
    Numbered {
        number: String,
        text: String,
    },
    TableRow {
        text: String,
        is_header: bool,
    },
}

/// Extracts unique `[[Target]]` / `[[Target|Alias]]` targets from Markdown, ignoring fenced code blocks.
pub fn extract_wikilinks(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_fence = false;

    for line in body.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        for (target, _label) in find_line_wikilinks(line) {
            let target_lc = target.to_lowercase();
            if !out.iter().any(|t: &String| t.to_lowercase() == target_lc) {
                out.push(target);
            }
        }
    }
    out
}

/// Extracts `#`, `##`, `###` headings outside fenced code blocks.
pub fn extract_outline(body: &str) -> Vec<OutlineItem> {
    let mut items = Vec::new();
    let mut in_fence = false;

    for (idx, line) in body.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("### ") {
            let t = clean_inline_markdown(rest.trim());
            if !t.is_empty() {
                items.push(OutlineItem {
                    level: 3,
                    title: t,
                    line: idx,
                });
            }
        } else if let Some(rest) = trimmed.strip_prefix("## ") {
            let t = clean_inline_markdown(rest.trim());
            if !t.is_empty() {
                items.push(OutlineItem {
                    level: 2,
                    title: t,
                    line: idx,
                });
            }
        } else if let Some(rest) = trimmed.strip_prefix("# ") {
            let t = clean_inline_markdown(rest.trim());
            if !t.is_empty() {
                items.push(OutlineItem {
                    level: 1,
                    title: t,
                    line: idx,
                });
            }
        }
    }
    items
}

/// Counts `(done, total)` inline Markdown tasks (`- [ ]` / `- [x]`) outside fenced code blocks.
pub fn count_markdown_tasks(body: &str) -> (u32, u32) {
    let mut done = 0u32;
    let mut total = 0u32;
    let mut in_fence = false;

    for line in body.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if trimmed.starts_with("- [ ] ") || trimmed.starts_with("* [ ] ") {
            total += 1;
        } else if trimmed.starts_with("- [x] ")
            || trimmed.starts_with("- [X] ")
            || trimmed.starts_with("* [x] ")
            || trimmed.starts_with("* [X] ")
        {
            done += 1;
            total += 1;
        }
    }
    (done, total)
}

/// Parses Markdown into structured blocks suitable for native Slint rendering (no WebView).
pub fn parse_markdown_blocks(body: &str) -> Vec<MarkdownBlock> {
    let mut blocks = Vec::new();
    let mut in_fence = false;
    let mut fence_lang = String::new();
    let mut fence_lines: Vec<&str> = Vec::new();
    let mut prev_was_table = false;

    for (line_idx, raw_line) in body.lines().enumerate() {
        let trimmed = raw_line.trim_start();

        if let Some(rest) = trimmed.strip_prefix("```") {
            prev_was_table = false;
            if in_fence {
                blocks.push(MarkdownBlock::CodeBlock {
                    lang: fence_lang.clone(),
                    code: fence_lines.join("\n"),
                });
                fence_lang.clear();
                fence_lines.clear();
                in_fence = false;
            } else {
                fence_lang = rest.trim().to_string();
                fence_lines.clear();
                in_fence = true;
            }
            continue;
        }

        if in_fence {
            fence_lines.push(raw_line);
            continue;
        }

        if trimmed.is_empty() {
            prev_was_table = false;
            continue;
        }

        // Horizontal rule: --- / *** / ___
        if is_horizontal_rule(trimmed) {
            prev_was_table = false;
            blocks.push(MarkdownBlock::HorizontalRule);
            continue;
        }

        // Markdown table row: | col1 | col2 |
        if trimmed.starts_with('|') && trimmed.ends_with('|') && trimmed.len() >= 3 {
            let inner = &trimmed[1..trimmed.len() - 1];
            let is_sep = inner
                .split('|')
                .all(|c| {
                    let t = c.trim();
                    !t.is_empty() && t.chars().all(|ch| ch == '-' || ch == ':')
                });
            if is_sep {
                prev_was_table = true;
                continue;
            }
            let formatted = inner
                .split('|')
                .map(|c| clean_inline_markdown(c.trim()))
                .collect::<Vec<_>>()
                .join("   │   ");
            blocks.push(MarkdownBlock::TableRow {
                text: formatted,
                is_header: !prev_was_table,
            });
            prev_was_table = true;
            continue;
        }
        prev_was_table = false;

        let links = find_line_wikilinks(trimmed);

        // Standalone single wiki-link line renders directly as a clickable link block.
        if links.len() == 1 {
            let is_only_link = trimmed.starts_with("[[")
                && trimmed.ends_with("]]")
                && !trimmed[2..trimmed.len() - 2].contains("]]");
            if is_only_link {
                let (target, label) = &links[0];
                blocks.push(MarkdownBlock::WikiLink {
                    target: target.clone(),
                    label: label.clone(),
                });
                continue;
            }
        }

        if let Some(rest) = trimmed.strip_prefix("### ") {
            blocks.push(MarkdownBlock::Heading {
                level: 3,
                text: clean_inline_markdown(rest.trim()),
            });
        } else if let Some(rest) = trimmed.strip_prefix("## ") {
            blocks.push(MarkdownBlock::Heading {
                level: 2,
                text: clean_inline_markdown(rest.trim()),
            });
        } else if let Some(rest) = trimmed.strip_prefix("# ") {
            blocks.push(MarkdownBlock::Heading {
                level: 1,
                text: clean_inline_markdown(rest.trim()),
            });
        } else if let Some(rest) = trimmed
            .strip_prefix("- [ ] ")
            .or_else(|| trimmed.strip_prefix("* [ ] "))
        {
            blocks.push(MarkdownBlock::Task {
                text: clean_inline_markdown(rest),
                checked: false,
                line_index: line_idx,
            });
        } else if let Some(rest) = trimmed
            .strip_prefix("- [x] ")
            .or_else(|| trimmed.strip_prefix("- [X] "))
            .or_else(|| trimmed.strip_prefix("* [x] "))
            .or_else(|| trimmed.strip_prefix("* [X] "))
        {
            blocks.push(MarkdownBlock::Task {
                text: clean_inline_markdown(rest),
                checked: true,
                line_index: line_idx,
            });
        } else if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            blocks.push(MarkdownBlock::Bullet {
                text: clean_inline_markdown(rest),
            });
        } else if let Some((num, rest)) = split_numbered_item(trimmed) {
            blocks.push(MarkdownBlock::Numbered {
                number: num,
                text: clean_inline_markdown(rest),
            });
        } else if let Some(rest) = trimmed.strip_prefix("> ") {
            blocks.push(MarkdownBlock::Quote {
                text: clean_inline_markdown(rest),
            });
        } else if trimmed == ">" {
            blocks.push(MarkdownBlock::Quote {
                text: String::new(),
            });
        } else {
            blocks.push(MarkdownBlock::Paragraph {
                text: clean_inline_markdown(trimmed),
            });
        }

        for (target, label) in links {
            blocks.push(MarkdownBlock::WikiLink { target, label });
        }
    }

    if in_fence && !fence_lines.is_empty() {
        blocks.push(MarkdownBlock::CodeBlock {
            lang: fence_lang,
            code: fence_lines.join("\n"),
        });
    }

    blocks
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.len() < 3 {
        return false;
    }
    compact.chars().all(|c| c == '-')
        || compact.chars().all(|c| c == '*')
        || compact.chars().all(|c| c == '_')
}

fn split_numbered_item(trimmed: &str) -> Option<(String, &str)> {
    let dot = trimmed.find(". ")?;
    if dot == 0 || dot > 4 {
        return None;
    }
    let num = &trimmed[..dot];
    if num.chars().all(|c| c.is_ascii_digit()) {
        Some((format!("{num}."), &trimmed[dot + 2..]))
    } else {
        None
    }
}

/// Rewrites `[[old_target]]` (and `[[old_target|Alias]]`) to `[[new_target]]` outside code fences.
/// Returns `Some(updated_body)` only if at least one link changed.
pub fn rewrite_wikilinks(body: &str, old_target: &str, new_target: &str) -> Option<String> {
    let old_lc = old_target.trim().to_lowercase();
    let new_clean = new_target.trim();
    if old_lc.is_empty() || new_clean.is_empty() || old_lc == new_clean.to_lowercase() {
        return None;
    }

    let mut changed = false;
    let mut in_fence = false;
    let mut out_lines = Vec::new();

    for line in body.split('\n') {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            out_lines.push(line.to_string());
            continue;
        }
        if in_fence {
            out_lines.push(line.to_string());
            continue;
        }

        let mut rebuilt = String::with_capacity(line.len());
        let mut rest = line;
        while let Some(open) = rest.find("[[") {
            rebuilt.push_str(&rest[..open]);
            let after_open = &rest[open + 2..];
            if let Some(close) = after_open.find("]]") {
                let inner = &after_open[..close];
                let (tgt, alias_opt) = if let Some((t, a)) = inner.split_once('|') {
                    (t.trim(), Some(a))
                } else {
                    (inner.trim(), None)
                };
                if tgt.to_lowercase() == old_lc {
                    changed = true;
                    rebuilt.push_str("[[");
                    rebuilt.push_str(new_clean);
                    if let Some(alias) = alias_opt {
                        rebuilt.push('|');
                        rebuilt.push_str(alias);
                    }
                    rebuilt.push_str("]]");
                } else {
                    rebuilt.push_str("[[");
                    rebuilt.push_str(inner);
                    rebuilt.push_str("]]");
                }
                rest = &after_open[close + 2..];
            } else {
                rebuilt.push_str("[[");
                rest = after_open;
            }
        }
        rebuilt.push_str(rest);
        out_lines.push(rebuilt);
    }

    if changed {
        Some(out_lines.join("\n"))
    } else {
        None
    }
}

/// Toggles `- [ ] ` <-> `- [x] ` on a specific 0-based line index of a Markdown body.
pub fn toggle_markdown_task_line(body: &str, line_index: usize) -> String {
    let lines: Vec<String> = body
        .split('\n')
        .enumerate()
        .map(|(i, line)| {
            if i != line_index {
                return line.to_string();
            }
            if let Some(pos) = line.find("- [ ] ") {
                format!("{}- [x] {}", &line[..pos], &line[pos + 6..])
            } else if let Some(pos) = line.find("- [x] ") {
                format!("{}- [ ] {}", &line[..pos], &line[pos + 6..])
            } else if let Some(pos) = line.find("- [X] ") {
                format!("{}- [ ] {}", &line[..pos], &line[pos + 6..])
            } else if let Some(pos) = line.find("* [ ] ") {
                format!("{}* [x] {}", &line[..pos], &line[pos + 6..])
            } else if let Some(pos) = line.find("* [x] ") {
                format!("{}* [ ] {}", &line[..pos], &line[pos + 6..])
            } else if let Some(pos) = line.find("* [X] ") {
                format!("{}* [ ] {}", &line[..pos], &line[pos + 6..])
            } else {
                line.to_string()
            }
        })
        .collect();
    lines.join("\n")
}

fn find_line_wikilinks(line: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let mut rest = line;
    while let Some(open) = rest.find("[[") {
        let after_open = &rest[open + 2..];
        let Some(close) = after_open.find("]]") else {
            break;
        };
        let inner = after_open[..close].trim();
        if !inner.is_empty() && !inner.contains('\n') {
            let (target, label) = if let Some((t, a)) = inner.split_once('|') {
                (t.trim().to_string(), a.trim().to_string())
            } else {
                (inner.to_string(), inner.to_string())
            };
            if !target.is_empty() {
                found.push((target, label));
            }
        }
        rest = &after_open[close + 2..];
    }
    found
}

fn clean_inline_markdown(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(open) = rest.find("[[") {
        out.push_str(&rest[..open]);
        let after = &rest[open + 2..];
        if let Some(close) = after.find("]]") {
            let inner = after[..close].trim();
            let display = inner
                .split_once('|')
                .map(|(_, a)| a.trim())
                .unwrap_or(inner);
            out.push_str(display);
            rest = &after[close + 2..];
        } else {
            out.push_str("[[");
            rest = after;
        }
    }
    out.push_str(rest);

    out = out.replace("**", "");
    out = out.replace("__", "");
    out = out.replace("==", "");
    out = out.replace("~~", "");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_wikilinks_outline_tasks_and_blocks() {
        let md = "# Wstęp\nZobacz [[Łódź]] oraz [[łódź|Miasto]] oraz [[Plan|Mój plan]].\n---\n1. Pierwszy\n- [ ] Zadanie 1\n- [x] Zadanie 2\n```\n# Nie nagłówek\n[[Ignoruj]]\n```\n## Szczegóły";
        assert_eq!(extract_wikilinks(md), vec!["Łódź", "Plan"]);
        assert_eq!(count_markdown_tasks(md), (1, 2));
        let outline = extract_outline(md);
        assert_eq!(outline.len(), 2);
        let toggled = toggle_markdown_task_line(md, 4);
        assert!(toggled.contains("- [x] Zadanie 1"));

        let rewritten = rewrite_wikilinks(md, "łódź", "Kraków").unwrap();
        assert!(rewritten.contains("[[Kraków]]"));
        assert!(rewritten.contains("[[Kraków|Miasto]]"));
        assert!(rewritten.contains("[[Ignoruj]]"));

        let stats = compute_text_stats("Jeden dwa trzy cztery");
        assert_eq!(stats.words, 4);
        assert_eq!(stats.reading_minutes, 1);
    }
}
