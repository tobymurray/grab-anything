//! Order keys that sort by plain byte comparison and always admit a key between any two.

use std::fmt;

/// Digits of the fractional part, in ascending byte order.
pub const DIGITS: &str = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const HEADS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyError {
    Invalid(String),
    NotOrdered { a: String, b: String },
    Exhausted,
}

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KeyError::Invalid(k) => write!(f, "invalid order key: {k:?}"),
            KeyError::NotOrdered { a, b } => write!(f, "order keys not ascending: {a:?} >= {b:?}"),
            KeyError::Exhausted => write!(f, "no order key available at this end"),
        }
    }
}

impl std::error::Error for KeyError {}

fn digit_value(c: u8) -> Option<usize> {
    DIGITS.bytes().position(|d| d == c)
}

fn head_value(c: u8) -> Option<usize> {
    HEADS.bytes().position(|d| d == c)
}

fn digit_at(i: usize) -> char {
    DIGITS.as_bytes()[i] as char
}

fn head_at(i: usize) -> char {
    HEADS.as_bytes()[i] as char
}

fn integer_length(head: u8) -> Option<usize> {
    let i = head_value(head)?;
    let half = HEADS.len() / 2;
    Some(if i < half { half - i + 1 } else { i - half + 2 })
}

fn integer_part(key: &str) -> Result<&str, KeyError> {
    let head = *key
        .as_bytes()
        .first()
        .ok_or_else(|| KeyError::Invalid(key.to_string()))?;
    let len = integer_length(head).ok_or_else(|| KeyError::Invalid(key.to_string()))?;
    if len > key.len() {
        return Err(KeyError::Invalid(key.to_string()));
    }
    Ok(&key[..len])
}

fn smallest_integer() -> String {
    let mut s = String::from(head_at(0));
    for _ in 0..HEADS.len() / 2 {
        s.push(digit_at(0));
    }
    s
}

fn validate(key: &str) -> Result<(), KeyError> {
    if !key.is_ascii() || key == smallest_integer() {
        return Err(KeyError::Invalid(key.to_string()));
    }
    let int = integer_part(key)?;
    let frac = &key[int.len()..];
    for c in int.bytes().skip(1).chain(frac.bytes()) {
        if digit_value(c).is_none() {
            return Err(KeyError::Invalid(key.to_string()));
        }
    }
    if frac.ends_with(digit_at(0)) {
        return Err(KeyError::Invalid(key.to_string()));
    }
    Ok(())
}

/// Whether `key` is a well-formed order key.
pub fn is_valid_key(key: &str) -> bool {
    validate(key).is_ok()
}

fn midpoint(a: &str, b: Option<&str>) -> String {
    let zero = digit_at(0);
    if let Some(b) = b {
        let mut n = 0;
        let ab = a.as_bytes();
        let bb = b.as_bytes();
        while n < bb.len() && ab.get(n).copied().unwrap_or(zero as u8) == bb[n] {
            n += 1;
        }
        if n > 0 {
            return format!("{}{}", &b[..n], midpoint(&a[n.min(a.len())..], Some(&b[n..])));
        }
    }
    let digit_a = a.bytes().next().and_then(digit_value).unwrap_or(0);
    let digit_b = b
        .and_then(|b| b.bytes().next())
        .and_then(digit_value)
        .unwrap_or(DIGITS.len());
    if digit_b - digit_a > 1 {
        let mid = (digit_a + digit_b).div_ceil(2);
        return digit_at(mid).to_string();
    }
    match b {
        Some(b) if b.len() > 1 => b[..1].to_string(),
        _ => format!("{}{}", digit_at(digit_a), midpoint(a.get(1..).unwrap_or(""), None)),
    }
}

fn increment_integer(x: &str) -> Option<String> {
    let bytes = x.as_bytes();
    let head = bytes[0];
    let mut trailing = String::new();
    for i in (1..bytes.len()).rev() {
        let d = digit_value(bytes[i]).unwrap_or(0) + 1;
        if d == DIGITS.len() {
            trailing.insert(0, digit_at(0));
        } else {
            return Some(format!("{}{}{}{}", head as char, &x[1..i], digit_at(d), trailing));
        }
    }
    let head_index = head_value(head)?;
    if head_index == HEADS.len() - 1 {
        return None;
    }
    let h = head_at(head_index + 1);
    let delta = integer_length(h as u8)? as isize - integer_length(head)? as isize;
    Some(match delta.signum() {
        1 => format!("{h}{trailing}{}", digit_at(0)),
        -1 => format!("{h}{}", &trailing[1..]),
        _ => format!("{h}{trailing}"),
    })
}

fn decrement_integer(x: &str) -> Option<String> {
    let bytes = x.as_bytes();
    let head = bytes[0];
    let last = digit_at(DIGITS.len() - 1);
    let mut trailing = String::new();
    for i in (1..bytes.len()).rev() {
        match digit_value(bytes[i]).unwrap_or(0).checked_sub(1) {
            None => trailing.insert(0, last),
            Some(d) => return Some(format!("{}{}{}{}", head as char, &x[1..i], digit_at(d), trailing)),
        }
    }
    let head_index = head_value(head)?;
    if head_index == 0 {
        return None;
    }
    let h = head_at(head_index - 1);
    let delta = integer_length(h as u8)? as isize - integer_length(head)? as isize;
    Some(match delta.signum() {
        1 => format!("{h}{trailing}{last}"),
        -1 => format!("{h}{}", &trailing[1..]),
        _ => format!("{h}{trailing}"),
    })
}

/// The first key of an empty sequence.
pub fn first_key() -> String {
    format!("{}{}", head_at(HEADS.len() / 2), digit_at(0))
}

/// A key strictly between `a` and `b`; `None` is the unbounded end on either side.
pub fn key_between(a: Option<&str>, b: Option<&str>) -> Result<String, KeyError> {
    if let Some(a) = a {
        validate(a)?;
    }
    if let Some(b) = b {
        validate(b)?;
    }
    if let (Some(a), Some(b)) = (a, b)
        && a >= b
    {
        return Err(KeyError::NotOrdered {
            a: a.to_string(),
            b: b.to_string(),
        });
    }
    match (a, b) {
        (None, None) => Ok(first_key()),
        (None, Some(b)) => {
            let ib = integer_part(b)?;
            let fb = &b[ib.len()..];
            let smallest = smallest_integer();
            if ib == smallest {
                return Ok(format!("{ib}{}", midpoint("", Some(fb))));
            }
            if ib < b {
                return Ok(ib.to_string());
            }
            let previous = decrement_integer(ib).ok_or(KeyError::Exhausted)?;
            if previous == smallest {
                return Ok(format!("{previous}{}", midpoint("", None)));
            }
            Ok(previous)
        }
        (Some(a), None) => {
            let ia = integer_part(a)?;
            let fa = &a[ia.len()..];
            Ok(increment_integer(ia).unwrap_or_else(|| format!("{ia}{}", midpoint(fa, None))))
        }
        (Some(a), Some(b)) => {
            let ia = integer_part(a)?;
            let fa = &a[ia.len()..];
            let ib = integer_part(b)?;
            let fb = &b[ib.len()..];
            if ia == ib {
                return Ok(format!("{ia}{}", midpoint(fa, Some(fb))));
            }
            let i = increment_integer(ia).ok_or(KeyError::Exhausted)?;
            if i.as_str() < b {
                return Ok(i);
            }
            Ok(format!("{ia}{}", midpoint(fa, None)))
        }
    }
}

/// `n` strictly increasing keys between `a` and `b`.
pub fn keys_between(a: Option<&str>, b: Option<&str>, n: usize) -> Result<Vec<String>, KeyError> {
    match n {
        0 => Ok(Vec::new()),
        1 => Ok(vec![key_between(a, b)?]),
        _ => match (a, b) {
            (_, None) => {
                let mut c = key_between(a, None)?;
                let mut out = vec![c.clone()];
                for _ in 1..n {
                    c = key_between(Some(&c), None)?;
                    out.push(c.clone());
                }
                Ok(out)
            }
            (None, Some(_)) => {
                let mut c = key_between(None, b)?;
                let mut out = vec![c.clone()];
                for _ in 1..n {
                    c = key_between(None, Some(&c))?;
                    out.push(c.clone());
                }
                out.reverse();
                Ok(out)
            }
            (Some(_), Some(_)) => {
                let mid = n / 2;
                let c = key_between(a, b)?;
                let mut out = keys_between(a, Some(&c), mid)?;
                out.push(c.clone());
                out.extend(keys_between(Some(&c), b, n - mid - 1)?);
                Ok(out)
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn kb(a: Option<&str>, b: Option<&str>) -> String {
        key_between(a, b).unwrap()
    }

    #[test]
    fn reference_vectors() {
        assert_eq!(kb(None, None), "a0");
        assert_eq!(kb(None, Some("a0")), "Zz");
        assert_eq!(kb(None, Some("Zz")), "Zy");
        assert_eq!(kb(Some("Zz"), None), "a0");
        assert_eq!(kb(Some("a0"), None), "a1");
        assert_eq!(kb(Some("a1"), None), "a2");
        assert_eq!(kb(Some("a0"), Some("a1")), "a0V");
        assert_eq!(kb(Some("a1"), Some("a2")), "a1V");
        assert_eq!(kb(Some("a0V"), Some("a1")), "a0l");
        assert_eq!(kb(Some("Zz"), Some("a0")), "ZzV");
        assert_eq!(kb(Some("Zz"), Some("a1")), "a0");
        assert_eq!(kb(None, Some("Y00")), "Xzzz");
        assert_eq!(kb(Some("bzz"), None), "c000");
        assert_eq!(kb(Some("a0"), Some("a0V")), "a0G");
        assert_eq!(kb(Some("a0"), Some("a0G")), "a08");
        assert_eq!(kb(Some("b125"), Some("b129")), "b127");
        assert_eq!(kb(Some("a0"), Some("a1V")), "a1");
        assert_eq!(kb(Some("Zz"), Some("a01")), "a0");
        assert_eq!(kb(None, Some("a0V")), "a0");
        assert_eq!(kb(None, Some("b999")), "b99");
        assert_eq!(kb(Some("a0V"), None), "a1");
        assert_eq!(kb(Some("a0V"), Some("a0l")), "a0d");
        assert!(matches!(
            key_between(None, Some("A00000000000000000000000000")),
            Err(KeyError::Invalid(_))
        ));
        assert_eq!(
            kb(None, Some("A00000000000000000000000001")),
            "A00000000000000000000000000V"
        );
        assert_eq!(
            kb(None, Some("A000000000000000000000000001")),
            "A000000000000000000000000000V"
        );
        assert_eq!(
            kb(Some("zzzzzzzzzzzzzzzzzzzzzzzzzzy"), None),
            "zzzzzzzzzzzzzzzzzzzzzzzzzzz"
        );
        assert_eq!(
            kb(Some("zzzzzzzzzzzzzzzzzzzzzzzzzzz"), None),
            "zzzzzzzzzzzzzzzzzzzzzzzzzzzV"
        );
    }

    #[test]
    fn invalid_keys_are_rejected_without_panicking() {
        for bad in ["", "a00", "0", "a", "!x", "a0é", "Zz0", "z"] {
            assert!(key_between(Some(bad), None).is_err(), "{bad:?}");
            assert!(!is_valid_key(bad), "{bad:?}");
        }
        assert!(matches!(
            key_between(Some("a1"), Some("a0")),
            Err(KeyError::NotOrdered { .. })
        ));
        assert!(matches!(
            key_between(Some("a0"), Some("a0")),
            Err(KeyError::NotOrdered { .. })
        ));
    }

    #[test]
    fn repeated_insertion_between_the_same_neighbours_stays_ordered() {
        let a = "a0".to_string();
        let mut b = "a1".to_string();
        let mut prev = a.clone();
        for _ in 0..2000 {
            let k = kb(Some(&a), Some(&b));
            assert!(a < k && k < b && is_valid_key(&k));
            let _ = prev;
            prev = k.clone();
            b = k;
        }
        let mut lo = "a0".to_string();
        for _ in 0..2000 {
            let k = kb(Some(&lo), Some("a1"));
            assert!(lo < k && k.as_str() < "a1" && is_valid_key(&k));
            lo = k;
        }
    }

    #[test]
    fn appends_and_prepends_stay_ordered() {
        let mut last = first_key();
        for _ in 0..2000 {
            let k = kb(Some(&last), None);
            assert!(last < k && is_valid_key(&k));
            last = k;
        }
        let mut first = first_key();
        for _ in 0..2000 {
            let k = kb(None, Some(&first));
            assert!(k < first && is_valid_key(&k));
            first = k;
        }
    }

    #[test]
    fn keys_between_yields_n_increasing_keys() {
        for (a, b) in [
            (None, None),
            (Some("a0"), None),
            (None, Some("a0")),
            (Some("a0"), Some("a1")),
        ] {
            let ks = keys_between(a, b, 25).unwrap();
            assert_eq!(ks.len(), 25);
            for w in ks.windows(2) {
                assert!(w[0] < w[1]);
            }
            if let Some(a) = a {
                assert!(a < ks[0].as_str());
            }
            if let Some(b) = b {
                assert!(ks[24].as_str() < b);
            }
            assert!(ks.iter().all(|k| is_valid_key(k)));
        }
        assert!(keys_between(None, None, 0).unwrap().is_empty());
    }

    proptest! {
        #[test]
        fn random_inserts_keep_strict_order(ops in proptest::collection::vec(0usize..1000, 1..300)) {
            let mut keys: Vec<String> = Vec::new();
            for op in ops {
                let idx = if keys.is_empty() { 0 } else { op % (keys.len() + 1) };
                let a = idx.checked_sub(1).map(|i| keys[i].as_str());
                let b = keys.get(idx).map(|s| s.as_str());
                let k = key_between(a, b).unwrap();
                prop_assert!(is_valid_key(&k));
                keys.insert(idx, k);
                for w in keys.windows(2) {
                    prop_assert!(w[0] < w[1], "{keys:?}");
                }
            }
        }
    }
}
