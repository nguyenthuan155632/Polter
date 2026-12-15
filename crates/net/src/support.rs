//! Small collection helpers.

/// Stable insertion sort for small collections.
pub fn insertion_sorted<T: Clone>(
    items: &[T],
    are_in_increasing_order: impl Fn(&T, &T) -> bool,
) -> Vec<T> {
    let mut result = items.to_vec();
    if result.len() <= 1 {
        return result;
    }
    for i in 1..result.len() {
        let key = result[i].clone();
        let mut j = i;
        while j > 0 && are_in_increasing_order(&key, &result[j - 1]) {
            result[j] = result[j - 1].clone();
            j -= 1;
        }
        result[j] = key;
    }
    result
}
