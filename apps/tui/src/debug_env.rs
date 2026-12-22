//! The debug build's duration overrides (#2405): an end-to-end test sets `RUSE_DEBUG_<NAME>_MS` on the
//! editor it starts to move a product timer out of its way (a resolve wait, the idle disk check, the
//! typeahead paint hold, the shutdown grace). [`duration`] is the one reader, so the release-profile scan
//! (#2391) and a reader have one name to look for. A release build reads nothing and keeps the product
//! value.

use std::time::Duration;

/// `product`, or in a debug build the whole milliseconds the environment variable `name` holds when it is
/// set to one. Each name is read once per process, at its first use: the editor never changes its own
/// environment, and a timer read on every pass stays cheap.
pub(crate) fn duration(name: &'static str, product: Duration) -> Duration {
    #[cfg(debug_assertions)]
    if let Some(set) = cached(name) {
        return set;
    }
    #[cfg(not(debug_assertions))]
    let _ = name;
    product
}

/// `name`'s override, read from the environment at the first ask.
#[cfg(debug_assertions)]
fn cached(name: &'static str) -> Option<Duration> {
    use std::sync::Mutex;
    static READ: Mutex<Vec<(&str, Option<Duration>)>> = Mutex::new(Vec::new());
    let mut read = READ
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(&(_, d)) = read.iter().find(|(n, _)| *n == name) {
        return d;
    }
    let d = millis(std::env::var(name).ok().as_deref());
    read.push((name, d));
    d
}

/// The duration a variable's value names: whole milliseconds, else none.
#[cfg(any(debug_assertions, test))]
fn millis(value: Option<&str>) -> Option<Duration> {
    value?.parse().ok().map(Duration::from_millis)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_whole_milliseconds_override() {
        assert_eq!(millis(Some("250")), Some(Duration::from_millis(250)));
        assert_eq!(millis(Some("0")), Some(Duration::ZERO));
        assert_eq!(millis(Some("600000")), Some(Duration::from_secs(600)));
        assert_eq!(millis(None), None);
        assert_eq!(millis(Some("")), None);
        assert_eq!(millis(Some("1.5")), None);
        assert_eq!(millis(Some("-1")), None);
        assert_eq!(millis(Some(" 5")), None);
    }

    #[test]
    fn an_unset_name_keeps_the_product_value() {
        let product = Duration::from_millis(500);
        let name = "RUSE_TEST_NEVER_SET_MS";
        assert_eq!(duration(name, product), product);
        assert_eq!(
            duration(name, product),
            product,
            "the cached answer is the same"
        );
    }
}
