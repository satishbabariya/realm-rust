//! A sort that leaves equal elements where `std::sort` of the GNU C++ library leaves them, because their order reaches files
//! and answers.
//!
//! What decides that order is this method, which the code here writes down on its own terms:
//! - A part with more than 16 elements is split around the median of its second, middle and last element. The part after the
//!   split is done first. After `2 * log2(n)` splits in a row, a heap sorts what is left.
//! - At the end, an insertion sort goes over everything.
//!
//! If `less` is not an order, the result has the same elements in some order.

#![forbid(unsafe_code)]

/// Parts up to this size are left to the insertion sort.
const SMALL: usize = 16;

pub(crate) fn sort<T: Copy>(s: &mut [T], less: impl Fn(&T, &T) -> bool + Copy) {
    if let Some(log) = s.len().checked_ilog2() {
        split(s, 2 * log, less);
        insertion_sort(s, less);
    }
}

fn split<T: Copy>(mut part: &mut [T], mut splits_left: u32, less: impl Fn(&T, &T) -> bool + Copy) {
    while part.len() > SMALL {
        if splits_left == 0 {
            return heap_sort(part, less);
        }
        splits_left -= 1;
        let at = partition(part, less);
        let (low, high) = part.split_at_mut(at);
        split(high, splits_left, less);
        part = low;
    }
}

/// Puts the pivot first, and what belongs before it before the index that this returns. Elements equal to the pivot can be on both
/// sides.
fn partition<T: Copy>(part: &mut [T], less: impl Fn(&T, &T) -> bool) -> usize {
    let (second, middle, last) = (1, part.len() / 2, part.len() - 1);
    let (small, big) = if less(&part[second], &part[middle]) { (second, middle) } else { (middle, second) };
    let median = if less(&part[big], &part[last]) {
        big
    } else if less(&part[small], &part[last]) {
        last
    } else {
        small
    };
    part.swap(0, median);

    let pivot = part[0];
    let (mut low, mut high) = (1, part.len());
    loop {
        low += part[low..].iter().take_while(|value| less(value, &pivot)).count();
        high = part[..high].iter().rposition(|value| !less(&pivot, value)).unwrap_or(0);
        if low >= high {
            return low;
        }
        part.swap(low, high);
        low += 1;
    }
}

fn insertion_sort<T: Copy>(s: &mut [T], less: impl Fn(&T, &T) -> bool) {
    for i in 1..s.len() {
        let value = s[i];
        let mut to = i;
        if i < SMALL && less(&value, &s[0]) {
            s.copy_within(..i, 1);
            to = 0;
        }
        while to > 0 && less(&value, &s[to - 1]) {
            s[to] = s[to - 1];
            to -= 1;
        }
        s[to] = value;
    }
}

fn heap_sort<T: Copy>(s: &mut [T], less: impl Fn(&T, &T) -> bool + Copy) {
    for root in (0..s.len() / 2).rev() {
        place(s, root, s[root], less);
    }
    for end in (1..s.len()).rev() {
        let value = s[end];
        s[end] = s[0];
        place(&mut s[..end], 0, value, less);
    }
}

/// Puts `value` into the heap below `root`, whose own value is free. The gap goes down to a leaf first, and the value goes up from
/// there.
fn place<T: Copy>(heap: &mut [T], root: usize, value: T, less: impl Fn(&T, &T) -> bool) {
    let mut gap = root;
    while let Some(left) = heap.get(2 * gap + 1) {
        let child = match heap.get(2 * gap + 2) {
            Some(right) if !less(right, left) => 2 * gap + 2,
            _ => 2 * gap + 1,
        };
        heap[gap] = heap[child];
        gap = child;
    }
    while gap > root && less(&heap[(gap - 1) / 2], &value) {
        heap[gap] = heap[(gap - 1) / 2];
        gap = (gap - 1) / 2;
    }
    heap[gap] = value;
}

#[cfg(test)]
mod tests {
    use super::sort;

    fn next(state: &mut u64) -> u64 {
        *state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        *state >> 33
    }

    /// The numbers are from a program in C++ that does the same with `std::sort` of GCC.
    #[test]
    fn equal_elements_end_where_gcc_puts_them() {
        let mut state = 1;
        for (len, keys, expected) in EXPECTED {
            let mut values: Vec<(u64, u64)> = (0..len).map(|i| (next(&mut state) % keys, i)).collect();
            sort(&mut values, |a, b| a.0 < b.0);
            assert!(values.is_sorted_by_key(|value| value.0));
            let hash = values.iter().fold(0u64, |hash, value| hash.wrapping_mul(1_000_003).wrapping_add(value.1));
            assert_eq!(hash, expected, "{len} elements, {keys} keys");
        }
    }

    /// An order of the elements that needs the heap: every split takes off only a few of them.
    #[test]
    fn heap_leaves_equal_elements_where_gcc_puts_them() {
        let half = 500;
        let mut values: Vec<(u64, u64)> = (1..=half)
            .map(|i| if i % 2 == 1 { i } else { half + i - 1 })
            .chain((1..=half).map(|i| 2 * i))
            .enumerate()
            .map(|(i, key)| (key / 3, i as u64))
            .collect();
        sort(&mut values, |a, b| a.0 < b.0);
        let hash = values.iter().fold(0u64, |hash, value| hash.wrapping_mul(1_000_003).wrapping_add(value.1));
        assert_eq!(hash, HEAP_EXPECTED);
    }

    const EXPECTED: [(u64, u64, u64); 13] = [
        (0, 1, 0),
        (1, 1, 0),
        (2, 1, 1),
        (15, 4, 14220918065204650721),
        (16, 4, 5151610384601170808),
        (17, 4, 15089128526688042802),
        (33, 5, 10922277935188295246),
        (100, 1, 6460270461509435390),
        (100, 10, 650813202894774974),
        (1000, 2, 17483685185617994148),
        (1000, 50, 7544481408966731284),
        (1000, 1000000, 12321361585056686610),
        (20000, 300, 6198042016487416120),
    ];
    const HEAP_EXPECTED: u64 = 7697844523657024144;
}
