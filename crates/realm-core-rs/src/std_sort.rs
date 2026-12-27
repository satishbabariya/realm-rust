//! `std::sort` of libstdc++ (introsort, then a final insertion sort), step by step, so that
//! equal elements end up where the C++ puts them. If `less` is not an order, the functions
//! can panic where the C++ reads outside the range.

#![forbid(unsafe_code)]

const THRESHOLD: usize = 16;

pub(crate) fn sort<T: Copy>(s: &mut [T], less: impl Fn(&T, &T) -> bool + Copy) {
    let n = s.len();
    if n == 0 {
        return;
    }
    let lg = 63 - (n as u64).leading_zeros() as usize;
    introsort_loop(s, 0, n, lg * 2, less);
    final_insertion_sort(s, 0, n, less);
}

fn introsort_loop<T: Copy>(
    s: &mut [T],
    first: usize,
    mut last: usize,
    mut depth: usize,
    less: impl Fn(&T, &T) -> bool + Copy,
) {
    while last - first > THRESHOLD {
        if depth == 0 {
            partial_sort_all(s, first, last, less);
            return;
        }
        depth -= 1;
        let cut = unguarded_partition_pivot(s, first, last, less);
        introsort_loop(s, cut, last, depth, less);
        last = cut;
    }
}

fn unguarded_partition_pivot<T: Copy>(
    s: &mut [T],
    first: usize,
    last: usize,
    less: impl Fn(&T, &T) -> bool + Copy,
) -> usize {
    let mid = first + (last - first) / 2;
    move_median_to_first(s, first, first + 1, mid, last - 1, less);
    unguarded_partition(s, first + 1, last, first, less)
}

fn move_median_to_first<T: Copy>(
    s: &mut [T],
    result: usize,
    a: usize,
    b: usize,
    c: usize,
    less: impl Fn(&T, &T) -> bool,
) {
    if less(&s[a], &s[b]) {
        if less(&s[b], &s[c]) {
            s.swap(result, b);
        } else if less(&s[a], &s[c]) {
            s.swap(result, c);
        } else {
            s.swap(result, a);
        }
    } else if less(&s[a], &s[c]) {
        s.swap(result, a);
    } else if less(&s[b], &s[c]) {
        s.swap(result, c);
    } else {
        s.swap(result, b);
    }
}

fn unguarded_partition<T: Copy>(
    s: &mut [T],
    mut first: usize,
    mut last: usize,
    pivot: usize,
    less: impl Fn(&T, &T) -> bool,
) -> usize {
    loop {
        while less(&s[first], &s[pivot]) {
            first += 1;
        }
        last -= 1;
        while less(&s[pivot], &s[last]) {
            last -= 1;
        }
        if first >= last {
            return first;
        }
        s.swap(first, last);
        first += 1;
    }
}

fn final_insertion_sort<T: Copy>(
    s: &mut [T],
    first: usize,
    last: usize,
    less: impl Fn(&T, &T) -> bool + Copy,
) {
    if last - first > THRESHOLD {
        insertion_sort(s, first, first + THRESHOLD, less);
        for i in first + THRESHOLD..last {
            unguarded_linear_insert(s, i, less);
        }
    } else {
        insertion_sort(s, first, last, less);
    }
}

fn insertion_sort<T: Copy>(
    s: &mut [T],
    first: usize,
    last: usize,
    less: impl Fn(&T, &T) -> bool + Copy,
) {
    if first == last {
        return;
    }
    for i in first + 1..last {
        if less(&s[i], &s[first]) {
            let val = s[i];
            s.copy_within(first..i, first + 1);
            s[first] = val;
        } else {
            unguarded_linear_insert(s, i, less);
        }
    }
}

fn unguarded_linear_insert<T: Copy>(s: &mut [T], mut last: usize, less: impl Fn(&T, &T) -> bool) {
    let val = s[last];
    let mut next = last - 1;
    while less(&val, &s[next]) {
        s[last] = s[next];
        last = next;
        next -= 1;
    }
    s[last] = val;
}

/// `__partial_sort(first, last, last)`: make_heap, then sort_heap.
fn partial_sort_all<T: Copy>(
    s: &mut [T],
    first: usize,
    last: usize,
    less: impl Fn(&T, &T) -> bool + Copy,
) {
    let len = last - first;
    if len >= 2 {
        let mut parent = (len - 2) / 2;
        loop {
            let value = s[first + parent];
            adjust_heap(s, first, parent, len, value, less);
            if parent == 0 {
                break;
            }
            parent -= 1;
        }
    }
    let mut l = last;
    while l - first > 1 {
        l -= 1;
        let value = s[l];
        s[l] = s[first];
        adjust_heap(s, first, 0, l - first, value, less);
    }
}

fn adjust_heap<T: Copy>(
    s: &mut [T],
    first: usize,
    mut hole: usize,
    len: usize,
    value: T,
    less: impl Fn(&T, &T) -> bool,
) {
    let top = hole;
    let mut second = hole;
    while second < (len - 1) / 2 {
        second = 2 * (second + 1);
        if less(&s[first + second], &s[first + second - 1]) {
            second -= 1;
        }
        s[first + hole] = s[first + second];
        hole = second;
    }
    if len & 1 == 0 && second == (len - 2) / 2 {
        second = 2 * (second + 1);
        s[first + hole] = s[first + second - 1];
        hole = second - 1;
    }
    // __push_heap
    let mut parent = hole.wrapping_sub(1) / 2;
    while hole > top && less(&s[first + parent], &value) {
        s[first + hole] = s[first + parent];
        hole = parent;
        parent = hole.wrapping_sub(1) / 2;
    }
    s[first + hole] = value;
}
