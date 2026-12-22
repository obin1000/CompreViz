//! Properties of the data in a file, and models of how small it could be.

use std::collections::BTreeMap;
use std::ops::Range;

use crate::document::Document;
use crate::model::*;

/// How often each value occurs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Distribution {
    /// Counts of the values below [`Self::DENSE`], as far as needed.
    small: Vec<u64>,
    large: BTreeMap<u64, u64>,
}

impl Distribution {
    const DENSE: u64 = 1 << 16;

    pub fn add(&mut self, value: u64) {
        if let Some(count) = self.small.get_mut(value as usize) {
            *count += 1;
        } else if value < Self::DENSE {
            self.small.resize((value as usize + 1).next_power_of_two(), 0);
            self.small[value as usize] = 1;
        } else {
            *self.large.entry(value).or_default() += 1;
        }
    }

    /// The values that occur and their counts, in ascending order.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (u64, u64)> + Clone {
        let small = self.small.iter().enumerate().map(|(value, &count)| (value as u64, count));
        small
            .filter(|&(_, count)| count > 0)
            .chain(self.large.iter().map(|(&value, &count)| (value, count)))
    }

    /// How many values were added.
    pub fn count(&self) -> u64 {
        self.iter().map(|(_, count)| count).sum()
    }

    pub fn distinct(&self) -> u64 {
        self.iter().count() as u64
    }

    pub fn min(&self) -> Option<u64> {
        self.iter().next().map(|(value, _)| value)
    }

    pub fn max(&self) -> Option<u64> {
        self.iter().next_back().map(|(value, _)| value)
    }

    pub fn mean(&self) -> Option<f64> {
        let sum: f64 = self.iter().map(|(value, count)| value as f64 * count as f64).sum();
        let count = self.count();
        (count > 0).then(|| sum / count as f64)
    }

    /// The mean squared distance from the mean.
    pub fn variance(&self) -> Option<f64> {
        let mean = self.mean()?;
        let sum: f64 =
            self.iter().map(|(value, count)| (value as f64 - mean).powi(2) * count as f64).sum();
        Some(sum / self.count() as f64)
    }

    /// Shannon entropy: the bits that an ideal code spends on a value, on
    /// average, if it only knows how often each one occurs.
    pub fn entropy(&self) -> Option<f64> {
        let total = self.count();
        (total > 0).then(|| ideal_bits(self.iter().map(|(_, count)| count)) / total as f64)
    }
}

/// The size of data that consists of symbols with these counts, if each takes
/// as many bits as its frequency justifies.
fn ideal_bits(counts: impl Iterator<Item = u64> + Clone) -> f64 {
    let total: u64 = counts.clone().sum();
    counts
        .filter(|&count| count > 0)
        .map(|count| count as f64 * (total as f64 / count as f64).log2())
        .sum()
}

/// What [`Document::analyse`] found.
#[derive(Clone, Debug)]
pub struct Analysis {
    /// The bytes in the file, including ones that are only partly concerned.
    pub stored: Distribution,
    /// The decompressed bytes.
    pub output: Distribution,
    /// The bytes that are not copied.
    pub literals: Distribution,
    /// How many bytes in a row are not copied.
    pub literal_runs: Distribution,
    pub copy_lengths: Distribution,
    pub copy_distances: Distribution,
    pub stats: Stats,
    /// Decompressed bytes that could not be determined, because they come
    /// from outside the file. They are left out of `output`.
    pub unknown: u64,
    /// Counts for each pair of neighbouring decompressed bytes.
    pairs: Vec<u64>,
}

impl Analysis {
    /// The bits needed for the decompressed data if every byte is coded ideally
    /// by its own frequency. Excludes a description of the frequencies.
    pub fn order_0_bits(&self) -> f64 {
        ideal_bits(self.output.iter().map(|(_, count)| count))
    }

    /// As [`Self::order_0_bits`], but by the frequency after the byte before
    /// it. Bytes without a known one before them count as 8 bits.
    pub fn order_1_bits(&self) -> f64 {
        let followers = self.pairs.chunks(256);
        let after_known: u64 = self.pairs.iter().sum();
        let first = self.output.count() - after_known;
        followers.map(|counts| ideal_bits(counts.iter().copied())).sum::<f64>() + first as f64 * 8.0
    }
}

impl Document {
    /// The segments within a node, or all of them.
    fn segments_in(&self, node: Option<NodeId>) -> Range<usize> {
        let Some(id) = node else { return 0..self.segments().len() };
        let end = self.node(id).subtree_end;
        self.segments().partition_point(|s| s.node < id)
            ..self.segments().partition_point(|s| s.node < end)
    }

    /// Works out properties of the data in a node, or in the whole file. That
    /// decompresses all of it, so `keep_going` is asked regularly whether to
    /// continue; `None` if not.
    pub fn analyse(&self, node: Option<NodeId>, keep_going: &dyn Fn() -> bool) -> Option<Analysis> {
        let mut result = Analysis {
            stored: Distribution::default(),
            output: Distribution::default(),
            literals: Distribution::default(),
            literal_runs: Distribution::default(),
            copy_lengths: Distribution::default(),
            copy_distances: Distribution::default(),
            stats: Stats::default(),
            unknown: 0,
            pairs: vec![0; 1 << 16],
        };
        let bits = node.map_or(BitRange::new(0, self.total_bits()), |id| self.node(id).bits);
        for &byte in &self.data()[bits.first_byte() as usize..bits.end_byte() as usize] {
            result.stored.add(byte.into());
        }

        let mut run = 0;
        let mut before = None;
        let finished = self.replay(node, keep_going, &mut |element, output| {
            result.stats.record(element);
            for &byte in output {
                match byte {
                    Some(byte) => {
                        result.output.add(byte.into());
                        if let Some(before) = before {
                            result.pairs[usize::from(before) << 8 | usize::from(byte)] += 1;
                        }
                    }
                    None => result.unknown += 1,
                }
                before = byte;
            }
            if let ElementKind::Copy { distance } = element.kind {
                result.copy_lengths.add(element.output_len);
                result.copy_distances.add(distance);
                if run > 0 {
                    result.literal_runs.add(run);
                    run = 0;
                }
            } else {
                run += element.output_len;
                for &byte in output.iter().flatten() {
                    result.literals.add(byte.into());
                }
            }
        });
        if run > 0 {
            result.literal_runs.add(run);
        }
        finished.then_some(result)
    }

    /// Goes through the elements of a node, or of the whole file, with the
    /// decompressed bytes that each of them produces. Returns false if
    /// `keep_going` put an end to it.
    pub(crate) fn replay(
        &self,
        node: Option<NodeId>,
        keep_going: &dyn Fn() -> bool,
        visit: &mut dyn FnMut(&Element, &[Option<u8>]),
    ) -> bool {
        /// Copies rarely go back further; the ones that do are looked up.
        const KEPT: usize = 64 << 10;
        const FLUSH: usize = 1 << 20;

        let range = self.segments_in(node);
        let Some(first) = self.segments().get(range.start).filter(|_| !range.is_empty()) else {
            return true;
        };
        // What comes before the node can be copied into it.
        let start = first.output.start;
        let known = start.saturating_sub(KEPT as u64).max(first.history_start);
        let mut recent = self.preview(known..start, keep_going);
        let mut steps = 0u32;
        let mut is_wanted = true;

        for segment in &self.segments()[range] {
            let id = self.node(segment.node).segment.expect("the node of a segment");
            let mut left = segment.element_count;
            let from = self.page_starts(id)[0];
            self.format().decode(self.data(), self.node(segment.node), from, &mut |element| {
                steps = steps.wrapping_add(1);
                if steps.is_multiple_of(4096) && !keep_going() {
                    is_wanted = false;
                    return false;
                }
                if recent.len() >= KEPT + FLUSH {
                    recent.drain(..recent.len() - KEPT);
                }
                let before = recent.len();
                match element.kind {
                    ElementKind::LiteralByte(byte) => recent.push(Some(byte)),
                    ElementKind::LiteralRun { data } => {
                        let bytes = &self.data()[data as usize..][..element.output_len as usize];
                        recent.extend(bytes.iter().map(|&byte| Some(byte)));
                    }
                    ElementKind::Copy { distance } => {
                        self.repeat(&mut recent, &element, distance, segment, keep_going);
                    }
                    ElementKind::End => {}
                }
                visit(&element, &recent[before..]);
                left -= 1;
                left > 0
            });
            if !is_wanted {
                return false;
            }
        }
        keep_going()
    }

    /// Appends the output of a copy to the `recent` output before it.
    fn repeat(
        &self,
        recent: &mut Vec<Option<u8>>,
        element: &Element,
        distance: u64,
        segment: &Segment,
        keep_going: &dyn Fn() -> bool,
    ) {
        let len = element.output_len as usize;
        let is_inside = element.output_start >= segment.history_start + distance;
        match recent.len().checked_sub(distance as usize) {
            Some(from) if is_inside && distance >= len as u64 => {
                recent.extend_from_within(from..from + len);
            }
            Some(from) if is_inside => {
                for i in from..from + len {
                    recent.push(recent[i]);
                }
            }
            _ => {
                let range = element.output_start..element.output_end();
                recent.extend(self.preview(range, keep_going));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn distribution(values: &[u64]) -> Distribution {
        let mut result = Distribution::default();
        values.iter().for_each(|&value| result.add(value));
        result
    }

    #[test]
    fn describes_values() {
        let d = distribution(&[2, 4, 4, 4, 5, 5, 7, 9]);
        assert_eq!((d.count(), d.distinct()), (8, 5));
        assert_eq!((d.min(), d.max()), (Some(2), Some(9)));
        assert_eq!((d.mean(), d.variance()), (Some(5.0), Some(4.0)));
        assert_eq!(d.entropy(), Some(2.1556390622295662));

        let d = distribution(&[70_000, 3, 70_000, 65_535]);
        assert_eq!(d.iter().collect::<Vec<_>>(), [(3, 1), (65_535, 1), (70_000, 2)]);
        assert_eq!(d.entropy(), Some(1.5));
    }

    #[test]
    fn copes_with_extremes() {
        let none = Distribution::default();
        assert_eq!((none.count(), none.min(), none.mean(), none.entropy()), (0, None, None, None));
        assert_eq!(distribution(&[7; 9]).entropy(), Some(0.0));
        assert_eq!(distribution(&(0..256).collect::<Vec<_>>()).entropy(), Some(8.0));
    }
}
