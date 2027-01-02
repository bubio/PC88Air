//! Which rows of a picture changed, so that only those go to the GPU.

use std::ops::Range;

/// Unchanged rows sent along with changed ones around them; a transfer of its
/// own costs more than a few rows.
const JOINED_GAP: usize = 32;

/// Whether two rows differ. Some C libraries compare slices byte by byte, or
/// without vector instructions, so this compares whole words itself.
pub(crate) fn differ(a: &[u32], b: &[u32]) -> bool {
    a.iter().zip(b).fold(0, |bits, (a, b)| bits | (a ^ b)) != 0
}

/// The rows to send for the `changed` ones, as few ranges in ascending order.
pub(crate) fn spans(changed: &[bool]) -> Vec<Range<usize>> {
    let mut spans: Vec<Range<usize>> = Vec::new();
    for (row, _) in changed.iter().enumerate().filter(|&(_, &changed)| changed) {
        match spans.last_mut() {
            Some(last) if row - last.end <= JOINED_GAP => last.end = row + 1,
            _ => spans.push(row..row + 1),
        }
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spans_of(rows: &[usize]) -> Vec<Range<usize>> {
        let mut changed = [false; 400];
        for &row in rows {
            changed[row] = true;
        }
        spans(&changed)
    }

    #[test]
    fn a_difference_in_any_pixel_counts() {
        for index in 0..19 {
            let mut other = [7; 19];
            other[index] = 6;
            assert!(differ(&[7; 19], &other), "pixel {index}");
        }
        assert!(!differ(&[7; 19], &[7; 19]));
    }

    #[test]
    fn unchanged_rows_send_nothing() {
        assert!(spans_of(&[]).is_empty());
    }

    #[test]
    fn rows_join_across_small_gaps_only() {
        assert_eq!(spans_of(&[0, 33, 67, 399]), [0..34, 67..68, 399..400]);
    }
}
