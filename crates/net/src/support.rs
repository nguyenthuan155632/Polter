//! Small collection helpers.

/// Stable insertion sort for small collections.
pub fn stable_sorted<T: Clone>(items: &[T], goes_before: impl Fn(&T, &T) -> bool) -> Vec<T> {
    let mut result = items.to_vec();
    if result.len() <= 1 {
        return result;
    }
    for i in 1..result.len() {
        let key = result[i].clone();
        let mut j = i;
        while j > 0 && goes_before(&key, &result[j - 1]) {
            result[j] = result[j - 1].clone();
            j -= 1;
        }
        result[j] = key;
    }
    result
}
