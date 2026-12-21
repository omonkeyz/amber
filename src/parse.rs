//! Parse one Markdown note: frontmatter, title, sections, links, summary.
use regex::Regex;
use std::sync::OnceLock;

use crate::config::SUMMARY_CHARS;

#[derive(Debug, Clone)]
pub struct Section {
    pub level: usize, // 0 = text before the first heading
    pub title: String,
    pub start: usize, // body line index of the heading
    pub end: usize,   // body line index after the section's own text
}

#[derive(Debug, Clone)]
pub struct Link {
    pub target: String,
    pub heading: String,
    pub line: usize, // 0-based line in the whole file (frontmatter counted)
    pub text: String,
}

#[derive(Debug, Default)]
pub struct Note {
    pub title: String,
    pub tags: Vec<String>,
    pub aliases: Vec<String>,
    pub body: String,
    pub lines: Vec<String>,
    pub sections: Vec<Section>,
    pub links: Vec<Link>,
    pub summary: String,
}

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).unwrap())
}
static FENCE: OnceLock<Regex> = OnceLock::new();
static HEADING: OnceLock<Regex> = OnceLock::new();
static WIKILINK: OnceLock<Regex> = OnceLock::new();
static TLDR: OnceLock<Regex> = OnceLock::new();
static FM_KEY: OnceLock<Regex> = OnceLock::new();
static NUMBERING: OnceLock<Regex> = OnceLock::new();

fn is_fence(line: &str) -> bool {
    re(&FENCE, r"^\s*(```|~~~)").is_match(line)
}

/// Decode bytes as UTF-8 (lossy), dropping a BOM.
pub fn decode(raw: &[u8]) -> String {
    let raw = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw);
    String::from_utf8_lossy(raw).replace("\r\n", "\n")
}

fn parse_list(value: &str) -> Vec<String> {
    let v = value.trim();
    let inner = v.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(v);
    inner
        .split(',')
        .map(|s| s.trim().trim_matches(|c| c == '\'' || c == '"').to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// (key/value pairs, body, number of file lines the frontmatter used)
pub fn split_frontmatter(text: &str) -> (Vec<(String, String)>, String, usize) {
    let lines: Vec<&str> = text.split('\n').collect();
    if lines.first().map(|l| l.trim()) != Some("---") {
        return (vec![], text.to_string(), 0);
    }
    let key_re = re(&FM_KEY, r"^([A-Za-z0-9_\-]+):\s*(.*)$");
    for i in 1..lines.len().min(200) {
        let t = lines[i].trim();
        if t == "---" || t == "..." {
            let mut fm: Vec<(String, String)> = vec![];
            for ln in &lines[1..i] {
                if let Some(c) = key_re.captures(ln) {
                    fm.push((c[1].to_lowercase(), c[2].trim().to_string()));
                } else if let Some(item) = ln.trim_start().strip_prefix("- ") {
                    // YAML block list under the previous key
                    if let Some(last) = fm.last_mut() {
                        if !last.1.is_empty() {
                            last.1.push_str(", ");
                        }
                        last.1.push_str(item.trim());
                    }
                }
            }
            return (fm, lines[i + 1..].join("\n"), i + 1);
        }
    }
    (vec![], text.to_string(), 0)
}

/// "Note#Head|Alias" -> ("Note", "Head"); `\|` (escaped pipe in tables) is handled.
pub fn parse_link(inner: &str) -> (String, String) {
    let inner = inner.replace("\\|", "|");
    let target = inner.split('|').next().unwrap_or("");
    let (t, h) = match target.split_once('#') {
        Some((a, b)) => (a, b),
        None => (target, ""),
    };
    let mut t = t.trim().to_string();
    if t.to_lowercase().ends_with(".md") {
        t.truncate(t.len() - 3);
    }
    (t, h.trim().to_string())
}

fn extract_summary(body: &str, lines: &[String]) -> String {
    if let Some(c) = re(&TLDR, r"(?s)<!--\s*tldr:start\s*-->(.*?)<!--\s*tldr:end\s*-->").captures(body) {
        let mut out = vec![];
        for ln in c[1].trim().lines() {
            let s = ln.trim_start().trim_start_matches('>').trim_start();
            if s.starts_with("[!tldr]") || s.is_empty() {
                continue;
            }
            out.push(s.to_string());
        }
        return truncate(&out.join("\n"), SUMMARY_CHARS * 2);
    }
    let mut para: Vec<&str> = vec![];
    let mut in_fence = false;
    for ln in lines {
        if is_fence(ln) {
            in_fence = !in_fence;
            continue;
        }
        let s = ln.trim();
        if in_fence || s.starts_with('#') || s.starts_with("<!--") || s.is_empty() {
            if !para.is_empty() {
                break;
            }
            continue;
        }
        para.push(s);
    }
    truncate(&para.join(" "), SUMMARY_CHARS)
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let cut: String = s.chars().take(max).collect();
    match cut.rfind(' ') {
        Some(i) => format!("{} ...", &cut[..i]),
        None => cut,
    }
}

pub fn parse(rel: &str, text: &str) -> Note {
    let (fm, body, fm_lines) = split_frontmatter(text);
    let lines: Vec<String> = body.split('\n').map(|s| s.to_string()).collect();
    let file = rel.rsplit('/').next().unwrap_or(rel);
    let title = file.strip_suffix(".md").or_else(|| file.strip_suffix(".MD")).unwrap_or(file).to_string();
    let get = |k: &str| fm.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str()).unwrap_or("");
    let tags = parse_list(get("tags")).into_iter().map(|t| t.trim_start_matches('#').to_string()).collect();
    let aliases = parse_list(get("aliases"));

    let head_re = re(&HEADING, r"^(#{1,6})\s+(.+?)\s*#*\s*$");
    let link_re = re(&WIKILINK, r"!?\[\[([^\[\]\n]+?)\]\]");
    let mut sections = vec![Section { level: 0, title: String::new(), start: 0, end: lines.len() }];
    let mut links = vec![];
    let mut in_fence = false;
    for (i, ln) in lines.iter().enumerate() {
        if is_fence(ln) {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if let Some(c) = head_re.captures(ln) {
            sections.last_mut().unwrap().end = i;
            sections.push(Section { level: c[1].len(), title: c[2].trim().to_string(), start: i, end: lines.len() });
        }
        for c in link_re.captures_iter(ln) {
            let (target, heading) = parse_link(&c[1]);
            if !target.is_empty() {
                let text: String = ln.trim().chars().take(300).collect();
                links.push(Link { target, heading, line: i + fm_lines, text });
            }
        }
    }
    let summary = extract_summary(&body, &lines);
    Note { title, tags, aliases, body, lines, sections, links, summary }
}

/// Body line range of the section called `name`, including its subsections.
/// Tries the exact title, then a prefix, then the title without leading numbering.
pub fn section_span(note: &Note, name: &str) -> Option<(usize, usize)> {
    let want = name.trim().trim_start_matches('#').trim().to_lowercase();
    let num = re(&NUMBERING, r"^[\d.)\s]+");
    let tests: [&dyn Fn(&str) -> bool; 3] = [
        &|t: &str| t == want,
        &|t: &str| t.starts_with(&want),
        &|t: &str| num.replace(t, "").starts_with(&want),
    ];
    for test in tests {
        for (idx, s) in note.sections.iter().enumerate() {
            if s.level > 0 && test(&s.title.to_lowercase()) {
                let end = note.sections[idx + 1..]
                    .iter()
                    .find(|t| t.level <= s.level)
                    .map(|t| t.start)
                    .unwrap_or(note.lines.len());
                return Some((s.start, end));
            }
        }
    }
    None
}
