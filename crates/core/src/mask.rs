//! Masking for two different jobs.
//!
//! `mask_pii` runs over text on its way *out* to a model, when the workspace
//! turns on privacy mode. `mask_cell` runs over values on their way *in* from
//! a connector, for columns `schema_entries` marks sensitive.
//!
//! Both keep enough shape for the model to reason ("this column holds
//! e-mails") while removing the value itself.

use once_cell::sync::Lazy;
use regex::Regex;

static EMAIL: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)\b[a-z0-9._%+\-]+@[a-z0-9.\-]+\.[a-z]{2,}\b").unwrap());

// Vietnamese mobile (0xxxxxxxxx / +84xxxxxxxxx) and generic international.
static PHONE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?:\+?\d{1,3}[\s.\-]?)?(?:\(?\d{2,4}\)?[\s.\-]?){2,4}\d{2,4}").unwrap()
});

// 13–19 digits with optional separators: card-shaped.
static CARD: Lazy<Regex> = Lazy::new(|| Regex::new(r"\b(?:\d[ \-]?){12,18}\d\b").unwrap());

/// Replace e-mails, phone-shaped and card-shaped strings with typed markers.
///
/// Order matters: cards are matched before phones, because a 16-digit card
/// also satisfies the looser phone pattern.
pub fn mask_pii(text: &str) -> String {
    let s = EMAIL.replace_all(text, "[email]");
    let s = CARD.replace_all(&s, |c: &regex::Captures<'_>| {
        if luhn_ok(c.get(0).map_or("", |m| m.as_str())) {
            "[card]".to_string()
        } else {
            c[0].to_string()
        }
    });
    PHONE
        .replace_all(&s, |c: &regex::Captures<'_>| {
            let m = &c[0];
            let digits = m.chars().filter(char::is_ascii_digit).count();
            // 9–12 digits is a phone; shorter is an ordinary number, longer was
            // already handled as a card.
            if (9..=12).contains(&digits) {
                "[phone]".to_string()
            } else {
                m.to_string()
            }
        })
        .into_owned()
}

/// Luhn check, so an order id like `1234567890123` is not called a card.
fn luhn_ok(s: &str) -> bool {
    let digits: Vec<u32> = s.chars().filter_map(|c| c.to_digit(10)).collect();
    if digits.len() < 13 {
        return false;
    }
    let sum: u32 = digits
        .iter()
        .rev()
        .enumerate()
        .map(|(i, &d)| {
            if i % 2 == 1 {
                let x = d * 2;
                if x > 9 { x - 9 } else { x }
            } else {
                d
            }
        })
        .sum();
    sum.is_multiple_of(10)
}

/// Mask a value from a column marked sensitive. Keeps a stable hint so the
/// user can still tell two rows apart without seeing the value.
pub fn mask_cell(value: &str) -> String {
    let v = value.trim();
    if v.is_empty() {
        return String::new();
    }
    if let Some((user, domain)) = v.split_once('@') {
        let head: String = user.chars().take(1).collect();
        return format!("{head}***@{domain}");
    }
    let chars: Vec<char> = v.chars().collect();
    if chars.len() <= 4 {
        return "***".into();
    }
    let tail: String = chars[chars.len() - 2..].iter().collect();
    format!("***{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emails_are_masked_but_the_sentence_survives() {
        let out = mask_pii("Contact an.nguyen@example.com about order 7781");
        assert_eq!(out, "Contact [email] about order 7781");
    }

    #[test]
    fn vietnamese_mobiles_are_masked() {
        assert!(mask_pii("goi 0912 345 678 nhe").contains("[phone]"));
        assert!(mask_pii("call +84 912 345 678").contains("[phone]"));
    }

    #[test]
    fn a_real_card_number_is_masked() {
        // Luhn-valid test number.
        assert!(mask_pii("card 4242 4242 4242 4242").contains("[card]"));
    }

    #[test]
    fn short_numbers_are_left_alone() {
        // Quantities, ids and years must not be mangled: a masked number the
        // model then reasons about would produce a wrong answer silently.
        let out = mask_pii("sold 1500 units in 2026 across 12 stores");
        assert_eq!(out, "sold 1500 units in 2026 across 12 stores");
    }

    #[test]
    fn cell_masking_keeps_the_domain_for_grouping() {
        assert_eq!(mask_cell("an.nguyen@example.com"), "a***@example.com");
    }

    #[test]
    fn cell_masking_keeps_a_tail_so_rows_stay_distinguishable() {
        assert_eq!(mask_cell("0912345678"), "***78");
        assert_eq!(mask_cell("abc"), "***");
        assert_eq!(mask_cell(""), "");
    }
}
