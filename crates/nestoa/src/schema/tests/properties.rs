//! Property tests of the names and keys written into schemas.

use super::names::{js_number_key, sanitize_name};
use proptest::prelude::*;

fn finite() -> impl Strategy<Value = f64> {
    any::<f64>().prop_filter("finite", |n| n.is_finite())
}

proptest! {
    /// A numeric key reads back as the number it was written from.
    #[test]
    fn js_number_key_round_trips(n in finite()) {
        let key = js_number_key(n);
        prop_assert_eq!(key.parse::<f64>().unwrap(), n, "{}", key);
    }

    /// Between 1e-6 and 1e21 JavaScript writes the plain decimal, as Rust's
    /// `Display` does; outside, an exponent with an explicit sign.
    #[test]
    fn js_number_key_matches_javascript_notation(n in finite().prop_filter("non-zero", |n| *n != 0.0)) {
        let key = js_number_key(n);
        if (1e-6..1e21).contains(&n.abs()) {
            prop_assert_eq!(key, format!("{n}"));
        } else {
            prop_assert!(key.contains("e+") || key.contains("e-"), "{}", key);
        }
    }

    #[test]
    fn sanitize_name_is_idempotent_and_safe(s in "\\PC{0,16}") {
        let once = sanitize_name(&s);
        prop_assert!(once.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'), "{}", once);
        prop_assert_eq!(once.chars().count(), s.chars().count());
        prop_assert_eq!(sanitize_name(&once), once);
    }
}
