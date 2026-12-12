use std::collections::HashSet;

/// The distinct words of `text`, lowercased, in the order they first appear.
pub fn unique_words(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut words = Vec::new();
    for word in text.split_whitespace() {
        let word = word.to_lowercase();
        if seen.insert(word.clone()) {
            words.push(word);
        }
    }
    words
}

#[cfg(test)]
mod tests {
    use super::unique_words;

    #[test]
    fn keeps_the_first_appearance_of_each_word() {
        assert_eq!(
            unique_words("the cat The dog  cat\nbird"),
            ["the", "cat", "dog", "bird"]
        );
    }

    #[test]
    fn an_empty_text_has_no_words() {
        assert!(unique_words(" \n\t").is_empty());
    }
}
