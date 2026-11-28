//! Shared editorial text helpers (CJK + Latin word counting).

use std::sync::LazyLock;

static CJK: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"[\p{Han}\p{Hiragana}\p{Katakana}\p{Hangul}]").expect("valid CJK regex")
});

static WORDS_EDITORIAL: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"[\p{L}\p{N}]+(?:['’-][\p{L}\p{N}]+)*").expect("valid word regex")
});

static WORDS_WITH_UNDERSCORE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"[\p{L}\p{N}]+(?:['’_-][\p{L}\p{N}]+)*").expect("valid word regex")
});

/// Counts individual CJK characters plus contiguous Latin/numeric words.
pub fn count_words(text: &str, join_underscore: bool) -> usize {
    let words = if join_underscore {
        &*WORDS_WITH_UNDERSCORE
    } else {
        &*WORDS_EDITORIAL
    };
    CJK.find_iter(text).count() + words.find_iter(&CJK.replace_all(text, " ")).count()
}

#[cfg(test)]
mod tests {
    use super::count_words;

    #[test]
    fn counts_mixed_cjk_and_latin_consistently() {
        assert_eq!(count_words("今天写了 hello-world", false), 5);
        assert_eq!(count_words("chapter_one two", true), 2);
        assert_eq!(count_words("chapter_one two", false), 3);
    }
}
