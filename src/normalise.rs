//! Dedup-key normalisation.

/// Unicode NFKC, then lowercase, then whitespace runs collapsed to one space
/// and trimmed.
pub fn normalise(s: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let folded: String = s.nfkc().collect::<String>().to_lowercase();
    folded.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalise_folds_nfkc_case_and_space() {
        assert_eq!(normalise("  ＡＢＣ   Déf "), "abc déf");
    }
}
