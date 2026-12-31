//! What the Live view reads of the Last 24 hours: how many Children each Project had running, per
//! UTC half hour.

use std::collections::BTreeMap;

pub const BUCKETS: usize = 48;
pub const BUCKET_SECS: i64 = 1800;

/// A Project's share of one bucket.
#[derive(Debug, PartialEq)]
pub struct Segment {
    pub project: String,
    /// Average number of the Project's Children running over the bucket.
    pub value: f64,
}

#[derive(Debug, PartialEq)]
pub struct Bucket {
    pub start: i64,
    /// `None` when the Events database does not reach back over the whole bucket, which is not the
    /// same as nothing running.
    pub segments: Option<Vec<Segment>>,
}

impl Bucket {
    pub fn total(&self) -> f64 {
        // A fold, since the sum of nothing is -0.0 and would print as such.
        self.segments
            .iter()
            .flatten()
            .map(|segment| segment.value)
            .fold(0.0, |sum, value| sum + value)
    }
}

/// Over the buckets that have data.
#[derive(Debug, PartialEq)]
pub struct Summary {
    /// Index into `Usage::buckets`; the most recent when several tie.
    pub busiest: usize,
    /// The busiest bucket's total.
    pub total: f64,
    pub mean: f64,
}

impl Summary {
    fn of(buckets: &[Bucket]) -> Option<Summary> {
        let totals: Vec<(usize, f64)> = buckets
            .iter()
            .enumerate()
            .filter(|(_, bucket)| bucket.segments.is_some())
            .map(|(index, bucket)| (index, bucket.total()))
            .collect();
        let (busiest, total) = totals
            .iter()
            .copied()
            .reduce(|best, next| if next.1 >= best.1 { next } else { best })?;
        let mean = totals.iter().map(|(_, total)| total).sum::<f64>() / totals.len() as f64;
        Some(Summary {
            busiest,
            total,
            mean,
        })
    }
}

pub struct Usage {
    pub buckets: Vec<Bucket>,
    pub summary: Option<Summary>,
}

/// Where the first bucket of the chart that ends at `now` begins.
pub fn window_start(now: i64) -> i64 {
    now.div_euclid(BUCKET_SECS) * BUCKET_SECS - (BUCKETS as i64 - 1) * BUCKET_SECS
}

pub fn build(now: i64, children: &[(String, i64, Option<i64>)], oldest: Option<i64>) -> Usage {
    let first = window_start(now);
    let buckets: Vec<Bucket> = (0..BUCKETS as i64)
        .map(|i| {
            let start = first + i * BUCKET_SECS;
            // The current bucket is only as long as it has been so far, so a Child running
            // through all of it reads 1.0 rather than a fraction of a half hour.
            let end = (start + BUCKET_SECS).min(now);
            let length = end - start;
            let mut by_project: BTreeMap<&str, i64> = BTreeMap::new();
            for (project, from, to) in children {
                let overlap = (to.unwrap_or(now).min(end) - (*from).max(start)).max(0);
                if overlap > 0 {
                    *by_project.entry(project).or_default() += overlap;
                }
            }
            let segments = by_project
                .into_iter()
                .map(|(project, seconds)| Segment {
                    project: project.to_string(),
                    value: seconds as f64 / length as f64,
                })
                .collect();
            // A bucket ending exactly at the oldest Event is out: nothing before it was recorded.
            let recorded = oldest.is_some_and(|oldest| start + BUCKET_SECS > oldest);
            Bucket {
                start,
                segments: recorded.then_some(segments),
            }
        })
        .collect();
    let summary = Summary::of(&buckets);
    Usage { buckets, summary }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Half-hour aligned, plus ten minutes into the current bucket.
    const NOW: i64 = 1_800_000 + 600;

    fn child(project: &str, start: i64, end: Option<i64>) -> (String, i64, Option<i64>) {
        (project.to_string(), start, end)
    }

    fn values(usage: &Usage, index: usize) -> Vec<(String, f64)> {
        usage.buckets[index]
            .segments
            .as_ref()
            .unwrap()
            .iter()
            .map(|s| (s.project.clone(), s.value))
            .collect()
    }

    #[test]
    fn a_finished_child_fills_the_buckets_it_covered() {
        let current = NOW - 600;
        // Covers the whole bucket before the current one and half of the one before that.
        let start = current - 2 * BUCKET_SECS + BUCKET_SECS / 2;
        let end = current;
        let usage = build(NOW, &[child("a", start, Some(end))], Some(0));
        assert_eq!(usage.buckets.len(), BUCKETS);
        assert_eq!(usage.buckets[0].start, current - 47 * BUCKET_SECS);
        assert_eq!(values(&usage, 47), vec![]);
        assert_eq!(values(&usage, 46), vec![("a".to_string(), 1.0)]);
        assert_eq!(values(&usage, 45), vec![("a".to_string(), 0.5)]);
        assert_eq!(values(&usage, 44), vec![]);
    }

    #[test]
    fn a_running_child_counts_up_to_now() {
        let current = NOW - 600;
        let start = current - 2 * BUCKET_SECS;
        let usage = build(NOW, &[child("a", start, None)], Some(0));
        assert_eq!(values(&usage, 47), vec![("a".to_string(), 1.0)]);
        assert_eq!(values(&usage, 46), vec![("a".to_string(), 1.0)]);
        assert_eq!(values(&usage, 45), vec![("a".to_string(), 1.0)]);
        assert_eq!(values(&usage, 44), vec![]);
    }

    #[test]
    fn projects_sharing_a_bucket_each_get_their_own_value() {
        let current = NOW - 600;
        let start = current - BUCKET_SECS;
        let children = [
            child("b", start, Some(start + BUCKET_SECS / 2)),
            child("a", start, Some(current)),
            child("a", start, Some(start + BUCKET_SECS / 2)),
        ];
        let usage = build(NOW, &children, Some(0));
        assert_eq!(
            values(&usage, 46),
            vec![("a".to_string(), 1.5), ("b".to_string(), 0.5)]
        );
    }

    #[test]
    fn buckets_ending_before_the_oldest_event_have_no_data() {
        let current = NOW - 600;
        let usage = build(NOW, &[], Some(current - 2 * BUCKET_SECS + 1));
        assert!(usage.buckets[..45].iter().all(|b| b.segments.is_none()));
        // Reaches into this bucket, so it still counts.
        assert_eq!(usage.buckets[45].segments, Some(vec![]));
        let usage = build(NOW, &[], Some(current - 2 * BUCKET_SECS));
        assert_eq!(usage.buckets[45].segments, Some(vec![]));
        assert_eq!(usage.buckets[44].segments, None);
        let usage = build(NOW, &[], None);
        assert!(usage.buckets.iter().all(|b| b.segments.is_none()));
    }

    #[test]
    fn the_summary_names_the_busiest_bucket_and_the_mean_of_those_with_data() {
        let current = NOW - 600;
        let first = current - 3 * BUCKET_SECS;
        let children = [
            child("a", first, Some(first + BUCKET_SECS)),
            child("b", first, Some(first + BUCKET_SECS / 2)),
            // Ties the busiest total, later.
            child("a", current - BUCKET_SECS, Some(current)),
            child("b", current - BUCKET_SECS, Some(current - BUCKET_SECS / 2)),
            // Before the oldest Event, so it is left out of both.
            child(
                "a",
                current - 10 * BUCKET_SECS,
                Some(current - 9 * BUCKET_SECS),
            ),
        ];
        let usage = build(NOW, &children, Some(first));
        let summary = usage.summary.unwrap();
        assert_eq!(summary.busiest, 46);
        assert_eq!(summary.total, 1.5);
        // Buckets 44 to 47 have data: 1.5, 0, 1.5 and 0.
        assert_eq!(summary.mean, 3.0 / 4.0);
        assert_eq!(usage.buckets[46].total(), 1.5);
        assert!(build(NOW, &children, None).summary.is_none());
    }
}
