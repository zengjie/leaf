//! Where a line may break between two characters with no space between
//! them, for text that mixes Chinese, Japanese or Korean with Latin script.
//!
//! `render::wrap_cells` breaks at spaces. Chinese and Japanese put no spaces
//! between words, so a sentence would be one long word: it would leave a gap
//! at the end of the line before it, and when too wide it would be cut at
//! any character, splitting English words inside it. Here a line may break
//! before or after any ideograph, kana, Hangul syllable or full-width sign,
//! but never inside a Latin word. Punctuation follows the usual rules for
//! Chinese and Japanese text: closing marks such as `，` and `）` never open
//! a line, and opening marks such as `（` and `“` never end one.
//!
//! This is a small part of Unicode's line breaking rules (UAX #14), enough
//! for a terminal grid. Reader fonts lay out text with parley, which follows
//! the full rules.

/// Whether a line may break between `before` and `after`, which touch.
pub fn breaks_between(before: char, after: char) -> bool {
    (is_ideographic(before) || is_ideographic(after))
        && !never_starts_a_line(after)
        && !never_ends_a_line(before)
}

/// Wraps plain text into lines at most `width` columns wide, for notes and
/// comments drawn on the cell grid. Each newline starts a line. Lines break
/// at spaces, which collapse to one, and where `breaks_between` allows; a
/// piece wider than a line breaks wherever it must.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    wrap_words(text, width, |paragraph| {
        paragraph.split_whitespace().collect()
    })
}

/// Like `wrap`, but keeps every space typed, for a draft being edited: the
/// cursor sits after the last space, and spaces inside a line show as typed.
/// Only the one space a line breaks at is dropped.
#[allow(dead_code)]
pub fn wrap_keeping_spaces(text: &str, width: usize) -> Vec<String> {
    wrap_words(text, width, |paragraph| paragraph.split(' ').collect())
}

/// Lays out each paragraph's words, one space apart.
fn wrap_words(text: &str, width: usize, words: impl Fn(&str) -> Vec<&str>) -> Vec<String> {
    use unicode_width::UnicodeWidthChar;
    let width = width.max(1);
    let cols = |c: char| c.width().unwrap_or(0);
    let mut out = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        let mut used = 0;
        for (index, word) in words(paragraph).into_iter().enumerate() {
            let mut spaced = index > 0;
            for piece in pieces(word) {
                let w: usize = piece.chars().map(cols).sum();
                let gap = usize::from(spaced);
                if used > 0 && used + gap + w > width {
                    out.push(std::mem::take(&mut line));
                    used = 0;
                } else if spaced {
                    line.push(' ');
                    used += 1;
                }
                spaced = false;
                for c in piece.chars() {
                    if used > 0 && used + cols(c) > width {
                        out.push(std::mem::take(&mut line));
                        used = 0;
                    }
                    line.push(c);
                    used += cols(c);
                }
            }
        }
        out.push(line);
    }
    out
}

/// A word split where `breaks_between` allows.
fn pieces(word: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut prev: Option<char> = None;
    for (at, c) in word.char_indices() {
        if prev.is_some_and(|p| breaks_between(p, c)) {
            out.push(&word[start..at]);
            start = at;
        }
        prev = Some(c);
    }
    out.push(&word[start..]);
    out
}

/// Characters each set apart from the next: Han ideographs, kana, Hangul,
/// and the full-width forms and punctuation used with them.
fn is_ideographic(c: char) -> bool {
    matches!(c,
        '\u{2E80}'..='\u{2FFF}'     // CJK radicals, Kangxi radicals
        | '\u{3000}'..='\u{303F}'   // CJK symbols and punctuation
        | '\u{3040}'..='\u{30FF}'   // Hiragana, Katakana
        | '\u{3100}'..='\u{31FF}'   // Bopomofo, Hangul compatibility jamo, Kanbun
        | '\u{3200}'..='\u{4DBF}'   // enclosed CJK, compatibility, extension A
        | '\u{4E00}'..='\u{9FFF}'   // CJK unified ideographs
        | '\u{A960}'..='\u{A97F}'   // Hangul jamo extended A
        | '\u{AC00}'..='\u{D7AF}'   // Hangul syllables
        | '\u{F900}'..='\u{FAFF}'   // CJK compatibility ideographs
        | '\u{FE30}'..='\u{FE4F}'   // CJK compatibility forms
        | '\u{FF00}'..='\u{FFEF}'   // full-width and half-width forms
        | '\u{20000}'..='\u{3FFFF}' // extensions B onward
    )
}

/// Closing punctuation and small kana, which stay with the character before.
fn never_starts_a_line(c: char) -> bool {
    "，。、；：？！）」』】》〉〕｝］〗〙〛”’…‥—～·・ー々〻ゝゞヽヾぁぃぅぇぉっゃゅょゎゕゖァィゥェォッャュョヮヵヶ％．,.;:!?)]}%'\""
        .contains(c)
}

/// Opening punctuation, which stays with the character after.
fn never_ends_a_line(c: char) -> bool {
    "（「『【《〈〔｛［〖〘〚“‘([{".contains(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_breaks_around_ideographs_but_not_inside_latin_words() {
        assert!(breaks_between('中', '文'));
        assert!(breaks_between('用', 'R'));
        assert!(breaks_between('t', '写'));
        assert!(breaks_between('か', 'な'));
        assert!(breaks_between('한', '국'));
        assert!(!breaks_between('R', 'u'));
        assert!(!breaks_between('1', '2'));
    }

    #[test]
    fn notes_wrap_between_chinese_characters_and_keep_english_words_whole() {
        assert_eq!(
            wrap("一个 我们用Rust写代码", 8),
            vec!["一个 我", "们用Rust", "写代码"]
        );
        assert_eq!(
            wrap("中文中文中文English", 15),
            vec!["中文中文中文", "English"]
        );
        assert_eq!(wrap("你好，世界", 4), vec!["你", "好，", "世界"]);
        assert_eq!(wrap("one  two three", 8), vec!["one two", "three"]);
        assert_eq!(wrap("abcdefghij", 4), vec!["abcd", "efgh", "ij"]);
        assert_eq!(wrap("a\n\nb", 9), vec!["a", "", "b"]);
    }

    #[test]
    fn a_draft_keeps_every_space_typed_and_drops_only_the_one_it_breaks_at() {
        assert_eq!(wrap_keeping_spaces("ab  ", 10), vec!["ab  "]);
        assert_eq!(wrap_keeping_spaces("a  b", 10), vec!["a  b"]);
        assert_eq!(wrap_keeping_spaces("  indented", 20), vec!["  indented"]);
        assert_eq!(wrap_keeping_spaces("one two", 3), vec!["one", "two"]);
        assert_eq!(wrap_keeping_spaces("中文中文", 4), vec!["中文", "中文"]);
        assert_eq!(wrap_keeping_spaces("a\nb", 10), vec!["a", "b"]);
    }

    #[test]
    fn closing_marks_stay_on_the_line_and_opening_marks_move_down() {
        assert!(!breaks_between('好', '，'));
        assert!(!breaks_between('文', '。'));
        assert!(!breaks_between('字', '）'));
        assert!(!breaks_between('—', '—'));
        assert!(!breaks_between('（', '中'));
        assert!(!breaks_between('“', '引'));
        assert!(breaks_between('，', '世'));
        assert!(breaks_between('文', '（'));
        assert!(breaks_between('”', '中'));
    }
}
