//! Lexical scoring, used when no embedding model is configured.
//!
//! This is not a fallback in the sense of "worse but present". For a question
//! like "doanh thu theo kênh" against a schema holding `orders.channel` and
//! `orders.total_vnd`, token overlap on bilingual descriptions does most of
//! the work, and it needs no model, no network and no index rebuild.
//!
//! Vietnamese is handled by folding diacritics, so "doanh thu" matches a
//! description written "Doanh Thu" and a question typed without tone marks —
//! which people do constantly.

use std::collections::HashSet;

/// Fold Vietnamese diacritics to ASCII and lower-case.
///
/// `Đơn hàng` becomes `don hang`, so a user typing `don hang` matches.
pub fn fold(text: &str) -> String {
    text.chars()
        .flat_map(|c| {
            let lower = c.to_lowercase().next().unwrap_or(c);
            let folded = match lower {
                'á' | 'à' | 'ả' | 'ã' | 'ạ' | 'ă' | 'ắ' | 'ằ' | 'ẳ' | 'ẵ' | 'ặ' | 'â' | 'ấ'
                | 'ầ' | 'ẩ' | 'ẫ' | 'ậ' => 'a',
                'é' | 'è' | 'ẻ' | 'ẽ' | 'ẹ' | 'ê' | 'ế' | 'ề' | 'ể' | 'ễ' | 'ệ' => {
                    'e'
                }
                'í' | 'ì' | 'ỉ' | 'ĩ' | 'ị' => 'i',
                'ó' | 'ò' | 'ỏ' | 'õ' | 'ọ' | 'ô' | 'ố' | 'ồ' | 'ổ' | 'ỗ' | 'ộ' | 'ơ' | 'ớ'
                | 'ờ' | 'ở' | 'ỡ' | 'ợ' => 'o',
                'ú' | 'ù' | 'ủ' | 'ũ' | 'ụ' | 'ư' | 'ứ' | 'ừ' | 'ử' | 'ữ' | 'ự' => {
                    'u'
                }
                'ý' | 'ỳ' | 'ỷ' | 'ỹ' | 'ỵ' => 'y',
                'đ' => 'd',
                other => other,
            };
            std::iter::once(folded)
        })
        .collect()
}

/// Split into comparable tokens. `total_vnd` yields `total` and `vnd`, so a
/// question about "total" matches a snake_case column.
pub fn tokens(text: &str) -> HashSet<String> {
    fold(text)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.len() > 1 && !STOPWORDS.contains(t))
        .map(str::to_string)
        .collect()
}

/// Words that carry no signal in either language. Deliberately short: an
/// aggressive list would drop `total`, `average` or `theo`, which do matter.
const STOPWORDS: &[&str] = &[
    "the", "and", "for", "with", "from", "how", "what", "many", "much", "show", "give", "list",
    "all", "are", "was", "were", "has", "have", "that", "this", "which", "per", "each", "cho",
    "cua", "la", "co", "bao", "nhieu", "nao", "hay", "nhung", "cac", "duoc", "va", "theo", "trong",
    "voi", "thi",
];

/// Overlap score in `[0, 1]`.
///
/// Weighted towards the query: matching most of the question's words matters
/// more than matching most of a long description's. Without that, a table with
/// a verbose description would always lose to one with a terse name.
pub fn score(question_tokens: &HashSet<String>, candidate_text: &str) -> f32 {
    if question_tokens.is_empty() {
        return 0.0;
    }
    let cand = tokens(candidate_text);
    if cand.is_empty() {
        return 0.0;
    }
    let hits = question_tokens.iter().filter(|t| cand.contains(*t)).count() as f32;
    let recall = hits / question_tokens.len() as f32;
    let precision = hits / cand.len() as f32;
    // Lean on recall; precision only breaks ties.
    0.8 * recall + 0.2 * precision
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vietnamese_diacritics_fold_so_untoned_typing_matches() {
        assert_eq!(fold("Đơn hàng"), "don hang");
        assert_eq!(fold("Doanh thu"), "doanh thu");
        assert_eq!(fold("Tỷ lệ huỷ"), "ty le huy");
        // And a question typed without tone marks folds to the same thing.
        assert_eq!(fold("don hang"), fold("đơn hàng"));
    }

    #[test]
    fn snake_case_columns_split_into_words() {
        let t = tokens("total_vnd created_at");
        assert!(t.contains("total"));
        assert!(t.contains("vnd"));
        assert!(t.contains("created"));
    }

    #[test]
    fn stopwords_in_both_languages_are_dropped() {
        let t = tokens("how many orders are there");
        assert!(t.contains("orders"));
        assert!(!t.contains("how"));
        assert!(!t.contains("many"));

        let vi = tokens("có bao nhiêu đơn hàng");
        assert!(vi.contains("don"));
        assert!(vi.contains("hang"));
        assert!(!vi.contains("bao"), "got {vi:?}");
    }

    #[test]
    fn the_right_table_outscores_the_wrong_one() {
        let q = tokens("revenue by channel");
        let orders = score(&q, "orders channel total_vnd revenue per order line");
        let patients = score(&q, "patients patient_code birth_year sex phone");
        assert!(
            orders > patients,
            "orders {orders} should beat patients {patients}"
        );
    }

    #[test]
    fn a_vietnamese_question_matches_a_vietnamese_description() {
        let q = tokens("doanh thu theo kênh");
        let good = score(&q, "orders — doanh thu theo kênh bán");
        let bad = score(&q, "inventory — tồn kho theo kho");
        assert!(good > bad, "good {good} vs bad {bad}");
    }

    #[test]
    fn a_verbose_description_does_not_beat_a_precise_one_on_length_alone() {
        let q = tokens("orders");
        let precise = score(&q, "orders");
        let verbose = score(
            &q,
            "orders with many many other words about shipping billing packaging logistics",
        );
        assert!(precise >= verbose);
    }

    #[test]
    fn an_empty_question_scores_zero_rather_than_matching_everything() {
        assert_eq!(score(&tokens("the and for"), "orders"), 0.0);
    }
}
