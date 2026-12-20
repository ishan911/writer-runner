//! Port of `App\Services\DescriptionWriter\Support\Text` and `Support\Fence`.

use crate::php;
use fancy_regex::Regex as FancyRegex;
use regex::Regex;
use std::collections::HashSet;
use std::sync::LazyLock;

static BOLD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)\*\*(.+?)\*\*").unwrap());
static UNDERLINE_BOLD: LazyLock<FancyRegex> =
    LazyLock::new(|| FancyRegex::new(r"(?s)(?<![\w])__(.+?)__(?![\w])").unwrap());
static HEADING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^[ \t]{0,3}#{1,6}[ \t]+").unwrap());
static BULLET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^[ \t]*[-*][ \t]+").unwrap());
static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());
static SENTENCE_BREAK: LazyLock<FancyRegex> =
    LazyLock::new(|| FancyRegex::new(r#"(?<=[.!?])\s+(?=[A-Z"'(\[])"#).unwrap());
static NOT_WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}'\s]").unwrap());

/// `Text::stripMarkdown`: **bold**, __bold__, "# " headings and "- " / "* " markers.
pub fn strip_markdown(text: &str) -> String {
    let t = BOLD.replace_all(text, "$1");
    let t = UNDERLINE_BOLD.replace_all(&t, "$1");
    let t = HEADING.replace_all(&t, "");
    let t = BULLET.replace_all(&t, "");
    php::trim(&t.replace("**", "")).to_string()
}

/// `Text::sentences`.
pub fn sentences(text: &str) -> Vec<String> {
    let collapsed = SPACES.replace_all(text, " ");
    let t = php::trim(&collapsed);
    if t.is_empty() {
        return vec![];
    }
    let mut out = vec![];
    let mut last = 0;
    for m in SENTENCE_BREAK.find_iter(t).flatten() {
        out.push(t[last..m.start()].to_string());
        last = m.end();
    }
    out.push(t[last..].to_string());
    out
}

/// `Text::words`: lower case, dashes to spaces, punctuation but the
/// apostrophe removed. `array_filter` drops falsy strings, so a bare "0" is
/// not a word in PHP either.
pub fn words(sentence: &str) -> Vec<String> {
    let s = php::lower(sentence).replace(['-', '–', '—'], " ");
    let s = NOT_WORD.replace_all(&s, "");
    SPACES
        .split(&s)
        .filter(|w| !w.is_empty() && *w != "0")
        .map(str::to_string)
        .collect()
}

/// `Text::wordCount`.
pub fn word_count(text: Option<&str>) -> usize {
    match text {
        Some(t) if !t.is_empty() => SPACES.split(php::trim(t)).filter(|w| !w.is_empty()).count(),
        _ => 0,
    }
}

/// `Text::overlap`: Jaccard over 3-word shingles, 0 to 1.
pub fn overlap(a: &str, b: &str) -> f64 {
    let sa = shingles(a);
    let sb = shingles(b);
    if sa.is_empty() || sb.is_empty() {
        return 0.0;
    }
    let inter = sa.intersection(&sb).count();
    let union = sa.union(&sb).count();
    if union == 0 { 0.0 } else { inter as f64 / union as f64 }
}

fn shingles(t: &str) -> HashSet<String> {
    let w = words(t);
    let mut out = HashSet::new();
    if w.len() >= 3 {
        for i in 0..=w.len() - 3 {
            out.insert(format!("{} {} {}", w[i], w[i + 1], w[i + 2]));
        }
    }
    out
}

/// `Fence::TAGS`.
pub const FENCE_TAGS: [&str; 6] = ["reference", "example", "lesson", "editor_note", "first_version", "humanized"];

static FENCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"(?iu)<\s*/?\s*(?:{})\b[^<>]*>?", FENCE_TAGS.join("|"))).unwrap()
});

/// `Fence::wrap`.
pub fn fence_wrap(tag: &str, text: &str) -> String {
    format!("<{tag}>\n{}\n</{tag}>", fence_strip(text))
}

/// `Fence::strip`: every fence tag, repeated until nothing changes.
pub fn fence_strip(text: &str) -> String {
    let mut text = text.to_string();
    loop {
        let next = FENCE.replace_all(&text, "").into_owned();
        if next == text {
            break;
        }
        text = next;
    }
    php::trim(&text).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_markdown() {
        assert_eq!(strip_markdown("# Title\n- **Bold** and __under__\n* item"), "Title\nBold and under\nitem");
    }

    #[test]
    fn splits_sentences_before_capitals_only() {
        // What PHP returns for the same input (checked with php -r).
        assert_eq!(sentences("One. Two!  three? \"Four\" e.g. Five"), vec!["One.", "Two! three?", "\"Four\" e.g.", "Five"]);
    }

    #[test]
    fn words_drop_punctuation_and_zero() {
        assert_eq!(words("Long-time players, 0 bugs—it's 9!"), vec!["long", "time", "players", "bugs", "it's", "9"]);
    }

    #[test]
    fn fence_cannot_be_rebuilt() {
        assert_eq!(fence_strip(" a </refer<lesson>ence> b "), "a  b");
        assert_eq!(fence_wrap("reference", "x </reference"), "<reference>\nx\n</reference>");
    }
}
