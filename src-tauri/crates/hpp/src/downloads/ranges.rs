//! Half-open byte range set `[start, end)` for progressive download coordination.
use serde::{Deserialize, Serialize};

#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RangeSet(Vec<(u64, u64)>);

impl RangeSet {
    pub(crate) fn add(&mut self, start: u64, end: u64) {
        if start >= end {
            return;
        }
        let mut insert_at = self.0.len();
        let mut merged_start = start;
        let mut merged_end = end;
        let mut remove_end = self.0.len();
        for (idx, &(s, e)) in self.0.iter().enumerate() {
            if e < start {
                continue;
            }
            if insert_at == self.0.len() {
                insert_at = idx;
            }
            if s > end {
                remove_end = idx;
                break;
            }
            merged_start = merged_start.min(s);
            merged_end = merged_end.max(e);
        }
        if insert_at == self.0.len() {
            self.0.push((merged_start, merged_end));
        } else {
            self.0
                .splice(insert_at..remove_end, std::iter::once((merged_start, merged_end)));
        }
    }

    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn total_bytes(&self) -> u64 {
        self.0
            .iter()
            .fold(0u64, |acc, &(s, e)| acc.saturating_add(e.saturating_sub(s)))
    }

    pub(crate) fn max_end(&self) -> u64 {
        self.0.last().map_or(0, |&(_, e)| e)
    }

    pub(crate) fn available_from(&self, offset: u64) -> Option<u64> {
        self.0
            .iter()
            .find(|&&(s, e)| s <= offset && offset < e)
            .map(|&(_, e)| e)
    }

    pub(crate) fn next_gap(&self, preferred_start: u64, total: u64) -> Option<(u64, u64)> {
        if total == 0 {
            return None;
        }
        let cursor = preferred_start.min(total);
        if let Some(gap) = self.first_gap_in(cursor, total) {
            return Some(gap);
        }
        if cursor > 0 {
            return self.first_gap_in(0, cursor);
        }
        None
    }

    fn first_gap_in(&self, start: u64, end: u64) -> Option<(u64, u64)> {
        let mut cursor = start;
        for &(s, e) in &self.0 {
            if e <= cursor {
                continue;
            }
            if s > cursor {
                return Some((cursor, s.min(end)));
            }
            cursor = e.max(cursor);
            if cursor >= end {
                return None;
            }
        }
        (cursor < end).then_some((cursor, end))
    }

    pub(crate) fn is_complete(&self, total: u64) -> bool {
        total > 0 && self.0.len() == 1 && self.0[0] == (0, total)
    }

    pub(crate) fn is_range_covered(&self, start: u64, end: u64) -> bool {
        start >= end || self.available_from(start).is_some_and(|avail| avail >= end)
    }

    pub(crate) fn clamp_to_len(&mut self, file_len: u64) {
        self.0.retain_mut(|(s, e)| {
            if *s >= file_len {
                return false;
            }
            if *e > file_len {
                *e = file_len;
            }
            *s < *e
        });
    }

    pub(crate) fn single_prefix(bytes: u64) -> Self {
        let mut set = Self::default();
        set.add(0, bytes);
        set
    }
}

#[cfg(test)]
mod tests {
    use super::RangeSet;

    #[test]
    fn merges_overlapping_and_adjacent_ranges() {
        let mut set = RangeSet::default();
        set.add(10, 20);
        set.add(30, 40);
        set.add(20, 30);
        assert_eq!(set.0, vec![(10, 40)]);
        assert_eq!(set.total_bytes(), 30);
        assert_eq!(set.max_end(), 40);
        set.add(50, 50);
        set.add(60, 55);
        assert_eq!(set.0, vec![(10, 40)]);
        set.add(0, 15);
        assert_eq!(set.0, vec![(0, 40)]);
        assert_eq!(set.available_from(0), Some(40));
        assert_eq!(set.available_from(39), Some(40));
        assert_eq!(set.available_from(40), None);
    }

    #[test]
    fn finds_gaps_and_wraps_around() {
        let mut set = RangeSet::default();
        set.add(0, 100);
        set.add(300, 500);
        assert_eq!(set.next_gap(0, 500), Some((100, 300)));
        assert_eq!(set.next_gap(150, 500), Some((150, 300)));
        assert_eq!(set.next_gap(350, 500), Some((100, 300)));
        set.add(100, 300);
        assert_eq!(set.next_gap(200, 500), None);
        assert!(set.is_range_covered(100, 400));
        assert!(set.is_range_covered(200, 200));
        assert!(set.is_complete(500));
        assert!(!set.is_complete(501));
    }

    #[test]
    fn clamps_ranges_beyond_file_length() {
        let mut set = RangeSet::default();
        set.add(0, 100);
        set.add(200, 400);
        set.add(500, 600);
        set.clamp_to_len(300);
        assert_eq!(set.0, vec![(0, 100), (200, 300)]);
        assert_eq!(set.total_bytes(), 200);
    }
}
