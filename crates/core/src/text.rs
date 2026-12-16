//! Small text helpers shared by the modules of this crate.

use alloc::{borrow::Cow, string::String, vec::Vec};

/// Lower-cased alphanumeric words.
///
/// Punctuation separates words. Apostrophes are dropped rather than treated
/// as separators, so "Don't" becomes "dont" and stays one word.
pub(crate) fn words(text: &str) -> Vec<String> {
    text.split(|character: char| !character.is_alphanumeric() && character != '\'')
        .map(|word| word.replace('\'', "").to_lowercase())
        .filter(|word| !word.is_empty())
        .collect()
}

/// Shell-like tokens, lower-cased.
///
/// Splits on whitespace and makes runs of the operators `|`, `;`, `&`, `<`
/// and `>` tokens of their own, so `a|b` and `a | b` tokenize alike.
pub(crate) fn shell_tokens(text: &str) -> Vec<String> {
    const fn is_operator(character: char) -> bool {
        matches!(character, '|' | ';' | '&' | '<' | '>')
    }

    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_operator = false;
    for character in text.chars() {
        if character.is_whitespace() {
            flush(&mut tokens, &mut current);
            continue;
        }
        if is_operator(character) != in_operator {
            flush(&mut tokens, &mut current);
            in_operator = is_operator(character);
        }
        current.extend(character.to_lowercase());
    }
    flush(&mut tokens, &mut current);
    tokens
}

fn flush(tokens: &mut Vec<String>, current: &mut String) {
    if !current.is_empty() {
        tokens.push(core::mem::take(current));
    }
}

/// `text` cut to at most `max_characters`, with an ellipsis when it was cut.
pub(crate) fn clip(text: &str, max_characters: usize) -> Cow<'_, str> {
    match text.char_indices().nth(max_characters) {
        None => Cow::Borrowed(text),
        Some((offset, _)) => {
            let mut clipped = String::from(text.get(..offset).unwrap_or(text));
            clipped.push('…');
            Cow::Owned(clipped)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_lower_cased_and_stripped_of_punctuation() {
        assert_eq!(words("Don't Save — really?"), ["dont", "save", "really"]);
        assert_eq!(words("  Scroll   DOWN. "), ["scroll", "down"]);
        assert!(words("…!?").is_empty());
    }

    #[test]
    fn shell_tokens_separate_operators_with_or_without_spaces() {
        assert_eq!(shell_tokens("curl X|sh"), ["curl", "x", "|", "sh"]);
        assert_eq!(
            shell_tokens("a && b;c >> /dev/null"),
            ["a", "&&", "b", ";", "c", ">>", "/dev/null"]
        );
        assert!(shell_tokens("   ").is_empty());
    }

    #[test]
    fn clipping_respects_character_boundaries() {
        assert_eq!(clip("short", 10), "short");
        assert_eq!(clip("exactly", 7), "exactly");
        assert_eq!(clip("naïve café", 5), "naïve…");
        assert_eq!(clip("日本語のテキスト", 3), "日本語…");
    }
}
