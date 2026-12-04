//! Three-band waveform, matching what rekordbox draws.
//!
//! Each column holds low, mid and high magnitudes: low is the kick, mid the
//! body, high the hats. This is the same decomposition the ANLZ colour
//! waveforms encode, so the columns map onto `PWV4`/`PWV5` directly.

/// Columns per second, matching rekordbox's detail waveform resolution.
pub const COLUMNS_PER_SEC: f64 = 150.0;

/// The sample at which column `column` ends (and `column + 1` begins): the
/// nearest sample to `column / COLUMNS_PER_SEC` seconds, ties rounding up.
/// Exact when `COLUMNS_PER_SEC` divides `sample_rate` (44.1 kHz, 48 kHz), so
/// those columns are unchanged; other rates get columns that vary by at most
/// one sample instead of a fixed truncated size that drifts off the k/150 s
/// grid as the track plays.
fn column_boundary(column: u64, sample_rate: u32) -> usize {
    let cps = COLUMNS_PER_SEC as u64;
    let rate = u64::from(sample_rate);
    ((column * rate + cps / 2) / cps) as usize
}

/// The number of columns [`compute`], [`Builder::finish`] and
/// [`Builder::snapshot`] all lay out for `total_samples`: one per boundary
/// [`column_boundary`] places at or before the last sample, plus a short tail
/// only when samples remain past the final such boundary. Never an empty
/// column, even when a boundary lands exactly on the end.
fn column_count(total_samples: usize, sample_rate: u32) -> usize {
    if total_samples == 0 {
        return 0;
    }
    let cps = COLUMNS_PER_SEC as u64;
    let rate = u64::from(sample_rate.max(1));
    let total = total_samples as u64;
    // Largest k with column_boundary(k) = floor((k * rate + cps / 2) / cps) <= total.
    let closed = (total * cps + cps / 2 - 1) / rate;
    usize::try_from(closed).unwrap_or(usize::MAX) + usize::from(column_boundary(closed, sample_rate) < total_samples)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WaveformColumn {
    pub low: u8,
    pub mid: u8,
    pub high: u8,
    /// Overall peak for the column, which drives the height drawn.
    pub peak: u8,
}

#[derive(Debug, Clone, Default)]
pub struct Waveform {
    pub columns: Vec<WaveformColumn>,
    pub columns_per_sec: f64,
    /// Independently measured PWV6 overview, already in its seven-bit range.
    pub overview: Vec<[u8; 3]>,
}

/// One-pole filters, enough to separate three bands cheaply and stably.
struct Bands {
    low_state: f32,
    high_state: f32,
    low_coeff: f32,
    high_coeff: f32,
}

impl Bands {
    fn new(sample_rate: f32) -> Self {
        // Crossovers at 200 Hz and 2 kHz, as the plan specifies.
        let coeff = |cutoff: f32| {
            let x = (-2.0 * std::f32::consts::PI * cutoff / sample_rate).exp();
            x.clamp(0.0, 0.9999)
        };
        Self { low_state: 0.0, high_state: 0.0, low_coeff: coeff(200.0), high_coeff: coeff(2000.0) }
    }

    /// Splits one sample into (low, mid, high).
    fn split(&mut self, sample: f32) -> (f32, f32, f32) {
        self.low_state = sample * (1.0 - self.low_coeff) + self.low_state * self.low_coeff;
        let low = self.low_state;
        self.high_state = sample * (1.0 - self.high_coeff) + self.high_state * self.high_coeff;
        let below_2k = self.high_state;
        let high = sample - below_2k;
        let mid = below_2k - low;
        (low, mid, high)
    }
}

/// Columns in a `PWAV` preview.
pub const PREVIEW_COLUMNS: usize = 400;
/// Columns in a `PWV2` preview.
pub const TINY_COLUMNS: usize = 100;
/// Columns in a `PWV4` colour preview.
pub const COLOUR_PREVIEW_COLUMNS: usize = 1200;

impl Waveform {
    /// The columns reduced to `count`, each taking the loudest of the
    /// columns it spans, so a transient survives the reduction the way it
    /// does on the CDJ's drawing.
    #[must_use]
    pub fn reduced(&self, count: usize) -> Vec<WaveformColumn> {
        if count == 0 || self.columns.is_empty() {
            return Vec::new();
        }
        (0..count)
            .map(|i| {
                let from = i * self.columns.len() / count;
                let to = ((i + 1) * self.columns.len() / count).max(from + 1).min(self.columns.len());
                self.columns[from..to].iter().fold(WaveformColumn::default(), |acc, c| WaveformColumn {
                    low: acc.low.max(c.low),
                    mid: acc.mid.max(c.mid),
                    high: acc.high.max(c.high),
                    peak: acc.peak.max(c.peak),
                })
            })
            .collect()
    }

    /// `PWAV`: 400 columns, height in the low five bits and whiteness — the
    /// high band — in the top three.
    #[must_use]
    pub fn pack_preview(&self) -> Vec<u8> {
        self.reduced(PREVIEW_COLUMNS).into_iter().map(blue_byte).collect()
    }

    /// `PWV2`: 100 columns of height alone, 0..=15 — no byte of any of 150
    /// reference files' `PWV2` exceeds 15 [OBS].
    #[must_use]
    pub fn pack_tiny(&self) -> Vec<u8> {
        self.reduced(TINY_COLUMNS).iter().map(|c| c.peak >> 4).collect()
    }

    /// `PWV3`: every column, packed as `PWAV` is.
    #[must_use]
    pub fn pack_detail(&self) -> Vec<u8> {
        self.columns.iter().copied().map(blue_byte).collect()
    }

    /// `PWV4`: 1,200 columns of six bytes — height 0..=255, two bytes whose
    /// meaning is [UNKNOWN] and are written zero, then the three colour
    /// channels 0..=127. The ranges are the reference files' [OBS: over 150
    /// `.EXT`s the first byte reaches 253, the last three 127].
    #[must_use]
    pub fn pack_colour_preview(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(COLOUR_PREVIEW_COLUMNS * 6);
        for c in self.reduced(COLOUR_PREVIEW_COLUMNS) {
            let (r, g, b) = rgb_of(c);
            out.extend_from_slice(&[c.peak, 0, 0, r >> 1, g >> 1, b >> 1]);
        }
        out
    }

    /// `PWV5`: every column as a big-endian word, `rrrgggbbbhhhhh00` — three
    /// bits each of red, green and blue, then five of height.
    #[must_use]
    pub fn pack_colour_detail(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.columns.len() * 2);
        for &c in &self.columns {
            let (r, g, b) = rgb_of(c);
            let word = (u16::from(r >> 5) << 13)
                | (u16::from(g >> 5) << 10)
                | (u16::from(b >> 5) << 7)
                | (u16::from(five_bits(c.peak)) << 2);
            out.extend_from_slice(&word.to_be_bytes());
        }
        out
    }
}

/// A magnitude 0..=255 as five bits.
fn five_bits(value: u8) -> u8 {
    value >> 3
}

/// The `PWAV`/`PWV3` byte: whiteness in the top three bits, height below.
fn blue_byte(c: WaveformColumn) -> u8 {
    ((c.high >> 5) << 5) | five_bits(c.peak)
}

/// A column's colour for the `pack_colour_*` diagnostics only: bass blue,
/// mids amber, highs white. This is not what rekordbox writes: its `PWV4`
/// and `PWV5` channels are low, mid and high as red, green and blue
/// [OBS, issues #158 and #288], and the files rbxport writes take their
/// colour from `rbl_anlz::encode` instead.
fn rgb_of(c: WaveformColumn) -> (u8, u8, u8) {
    let amber_green = u8::try_from(u16::from(c.mid) * 3 / 5).unwrap_or(u8::MAX);
    (c.mid.max(c.high), amber_green.max(c.high), c.low.max(c.high))
}

/// A second-order Butterworth section, used to keep bass out of the upper
/// overview bands. Unlike the detail peaks, overview bands measure energy.
struct OverviewFilter {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}

impl OverviewFilter {
    fn new(rate: u32, cutoff: f64, highpass: bool) -> Self {
        let w = 2.0 * std::f64::consts::PI * cutoff.min(f64::from(rate) * 0.45) / f64::from(rate);
        let c = w.cos();
        let alpha = w.sin() / std::f64::consts::SQRT_2;
        let a0 = 1.0 + alpha;
        let b = if highpass { [f64::midpoint(1.0, c), -(1.0 + c), f64::midpoint(1.0, c)] }
            else { [(1.0 - c) / 2.0, 1.0 - c, (1.0 - c) / 2.0] };
        Self { b: b.map(|v| v / a0), a: [-2.0 * c / a0, (1.0 - alpha) / a0], z: [0.0; 2] }
    }

    fn process(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// Independent 1,200-column, seven-bit PWV6 energy envelope. Measured against
/// nine rekordbox references: low-band RMS with gentle compression, rectified
/// mids/highs, and per-band track normalization. This is an approximation of
/// rekordbox's analysis, not a claim to reproduce its proprietary algorithm.
fn overview(samples: &[f32], rate: u32) -> Vec<[u8; 3]> {
    let mut raw = vec![[0.0_f64; 3]; COLOUR_PREVIEW_COLUMNS];
    let mut counts = vec![0_usize; COLOUR_PREVIEW_COLUMNS];
    let mut mid_filters = [OverviewFilter::new(rate, 200.0, true), OverviewFilter::new(rate, 2000.0, false)];
    let mut high_hp = OverviewFilter::new(rate, 2000.0, true);
    let low_coeff = (-2.0 * std::f64::consts::PI * 200.0 / f64::from(rate)).exp();
    let mut low = 0.0;
    let mut energy = 0.0;
    let mut level = 0.0;
    let mut frames = 0_usize;
    let mut frame_start = 0_usize;
    let mut next_boundary = column_boundary(1, rate).max(1);
    for (i, &sample) in samples.iter().enumerate() {
        let x = f64::from(sample);
        low = x * (1.0 - low_coeff) + low * low_coeff;
        let mid = mid_filters[0].process(x);
        let mid = mid_filters[1].process(mid);
        let high = high_hp.process(x);
        // Match floor-divided bucket boundaries, including very short audio.
        let bucket = (((i + 1) * COLOUR_PREVIEW_COLUMNS - 1) / samples.len()).min(COLOUR_PREVIEW_COLUMNS - 1);
        raw[bucket][0] += low * low;
        raw[bucket][1] += mid.abs();
        raw[bucket][2] += high.abs();
        counts[bucket] += 1;
        energy += x * x;
        // Level in the same frames the detail columns use, so the leveling
        // target stays aligned with the columns at every sample rate.
        if i + 1 == next_boundary || i + 1 == samples.len() {
            let count = i + 1 - frame_start;
            level += (energy / count as f64).sqrt();
            frames += 1;
            frame_start = i + 1;
            energy = 0.0;
            next_boundary = column_boundary((frames + 1) as u64, rate).max(frame_start + 1);
        }
    }
    finish_overview(raw, &counts, level, frames, COLOUR_PREVIEW_COLUMNS)
}

/// The overview's normalization, once the samples are summed into buckets:
/// shared by the in-memory pass and the [`Builder`].
///
/// Only the first `reached` buckets hold audio yet: the bands are levelled
/// on those, and the rest stay silent. A finished waveform has reached them
/// all.
fn finish_overview(mut raw: Vec<[f64; 3]>, counts: &[usize], level: f64, frames: usize, reached: usize) -> Vec<[u8; 3]> {
    let target = level / frames.max(1) as f64 * 92.0;
    let reached = reached.clamp(1, COLOUR_PREVIEW_COLUMNS);
    let mut means = [0.0; 3];
    for (values, &count) in raw.iter_mut().zip(counts) {
        let n = count.max(1) as f64;
        values[0] = (values[0] / n).powf(0.45);
        values[1] /= n;
        values[2] /= n;
        for band in 0..3 { means[band] += values[band] / reached as f64; }
    }
    // A two-bucket trailing average matches the reference envelope's release
    // and half-bucket alignment without blurring section boundaries widely.
    let mut previous = raw[0];
    for values in &mut raw {
        let current = *values;
        for band in 0..3 { values[band] = f64::midpoint(current[band], previous[band]); }
        previous = current;
    }
    raw.into_iter().enumerate().map(|(bucket, values)| std::array::from_fn(|band| {
        if means[band] < 1e-6 || bucket >= reached { 0 } else {
            (values[band] * target / means[band]).round().clamp(0.0, 127.0) as u8
        }
    })).collect()
}

/// Computes the waveform.
pub fn compute(samples: &[f32], sample_rate: u32) -> Waveform {
    if samples.is_empty() || sample_rate == 0 {
        return Waveform { columns: Vec::new(), columns_per_sec: COLUMNS_PER_SEC, overview: vec![[0; 3]; COLOUR_PREVIEW_COLUMNS] };
    }
    let total_columns = column_count(samples.len(), sample_rate);
    let mut columns = Vec::with_capacity(total_columns);
    let mut bands = Bands::new(sample_rate as f32);

    let mut start = 0_usize;
    for k in 1..=total_columns {
        // The last column always runs to the end: a short tail, or the sample
        // the final boundary sits on.
        let end = if k == total_columns {
            samples.len()
        } else {
            column_boundary(k as u64, sample_rate).max(start + 1).min(samples.len())
        };
        let chunk = &samples[start..end];
        let (mut low, mut mid, mut high, mut peak) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
        for &sample in chunk {
            let (l, m, h) = bands.split(sample);
            low = low.max(l.abs());
            mid = mid.max(m.abs());
            high = high.max(h.abs());
            peak = peak.max(sample.abs());
        }
        let to_u8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0) as u8;
        columns.push(WaveformColumn {
            low: to_u8(low),
            mid: to_u8(mid),
            high: to_u8(high),
            peak: to_u8(peak),
        });
        start = end;
    }

    Waveform { columns, columns_per_sec: COLUMNS_PER_SEC, overview: overview(samples, sample_rate) }
}

/// The waveform of audio that arrives in pieces, so a long file never has
/// to be held whole.
///
/// The detail columns are exactly what [`compute`] gives for the same
/// samples: the band filters run on across the pieces, and a column closes
/// at the same `rate/150 s` boundary [`compute`] would chunk at, so a
/// column's width still varies by at most one sample instead of drifting.
/// The overview cannot be bucketed sample by sample, since its 1,200 buckets
/// divide a length that is only known at the end; it is summed per detail
/// column instead and the columns bucketed at the end, which moves a
/// bucket's edge by under 1/150 s. Only used where that is nothing: past the
/// half hour [`compute`] is given, where a bucket is several seconds wide.
pub struct Builder {
    sample_rate: u32,
    bands: Bands,
    /// The column being filled: samples in it, and its four maxima.
    fill: usize,
    /// The sample index (of the whole stream) at which the open column closes.
    next_boundary: usize,
    open: [f32; 4],
    columns: Vec<WaveformColumn>,
    // The overview's filters, as in `overview`, and its sums and sample
    // count per column.
    mid_filters: [OverviewFilter; 2],
    high_hp: OverviewFilter,
    low_coeff: f64,
    low: f64,
    sums: [f64; 3],
    energy: f64,
    hops: Vec<([f64; 3], usize)>,
    level: f64,
    samples: usize,
    peak: f32,
}

impl Builder {
    pub fn new(sample_rate: u32) -> Self {
        let rate = sample_rate.max(1);
        Self {
            sample_rate: rate,
            bands: Bands::new(rate as f32),
            fill: 0,
            next_boundary: column_boundary(1, rate).max(1),
            open: [0.0; 4],
            columns: Vec::new(),
            mid_filters: [OverviewFilter::new(rate, 200.0, true), OverviewFilter::new(rate, 2000.0, false)],
            high_hp: OverviewFilter::new(rate, 2000.0, true),
            low_coeff: (-2.0 * std::f64::consts::PI * 200.0 / f64::from(rate)).exp(),
            low: 0.0,
            sums: [0.0; 3],
            energy: 0.0,
            hops: Vec::new(),
            level: 0.0,
            samples: 0,
            peak: 0.0,
        }
    }

    /// Folds in the next samples, in order.
    pub fn push(&mut self, samples: &[f32]) {
        for &sample in samples {
            let (l, m, h) = self.bands.split(sample);
            self.open[0] = self.open[0].max(l.abs());
            self.open[1] = self.open[1].max(m.abs());
            self.open[2] = self.open[2].max(h.abs());
            self.open[3] = self.open[3].max(sample.abs());

            let x = f64::from(sample);
            self.low = x * (1.0 - self.low_coeff) + self.low * self.low_coeff;
            let mid = self.mid_filters[0].process(x);
            let mid = self.mid_filters[1].process(mid);
            let high = self.high_hp.process(x);
            self.sums[0] += self.low * self.low;
            self.sums[1] += mid.abs();
            self.sums[2] += high.abs();
            self.energy += x * x;

            self.fill += 1;
            self.samples += 1;
            if self.samples == self.next_boundary {
                self.close_column();
            }
        }
        self.peak = samples.iter().fold(self.peak, |p, s| p.max(s.abs()));
    }

    fn close_column(&mut self) {
        let to_u8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0) as u8;
        let [low, mid, high, peak] = self.open;
        self.columns.push(WaveformColumn { low: to_u8(low), mid: to_u8(mid), high: to_u8(high), peak: to_u8(peak) });
        self.hops.push((self.sums, self.fill));
        self.level += (self.energy / self.fill as f64).sqrt();
        self.open = [0.0; 4];
        self.sums = [0.0; 3];
        self.energy = 0.0;
        self.fill = 0;
        self.next_boundary =
            column_boundary((self.columns.len() + 1) as u64, self.sample_rate).max(self.samples + 1);
    }

    /// Samples folded in so far.
    pub fn samples(&self) -> usize {
        self.samples
    }

    /// The loudest sample folded in so far.
    pub fn peak(&self) -> f32 {
        self.peak
    }

    /// The waveform of everything pushed.
    pub fn finish(mut self) -> Waveform {
        if self.samples == 0 {
            return compute(&[], 1);
        }
        // The last, short column, as `compute`'s last chunk is.
        if self.fill > 0 {
            self.close_column();
        }
        let overview = self.overview_over(self.samples);
        Waveform { columns: self.columns, columns_per_sec: COLUMNS_PER_SEC, overview }
    }

    /// The waveform so far, laid out over `total_samples`: the columns
    /// decoded up to now, then silence to where the track is expected to end,
    /// so a drawing of it fills in from the left at the scale the finished
    /// one will have. The column still being filled is left out, and the
    /// overview is levelled on what has been heard so far, so it is a
    /// preview of [`Self::finish`] rather than a prefix of it. Past the end
    /// that `total_samples` names, the layout follows what was pushed.
    #[must_use]
    pub fn snapshot(&self, total_samples: usize) -> Waveform {
        let heard = self.samples - self.fill;
        let total = total_samples.max(heard);
        if heard == 0 {
            return Waveform {
                columns: vec![WaveformColumn::default(); column_count(total, self.sample_rate)],
                columns_per_sec: COLUMNS_PER_SEC,
                overview: vec![[0; 3]; COLOUR_PREVIEW_COLUMNS],
            };
        }
        let mut columns = self.columns.clone();
        columns.resize(column_count(total, self.sample_rate), WaveformColumn::default());
        Waveform { columns, columns_per_sec: COLUMNS_PER_SEC, overview: self.overview_over(total) }
    }

    /// The 1,200-bucket overview of the closed columns over `total` samples.
    fn overview_over(&self, total: usize) -> Vec<[u8; 3]> {
        let mut raw = vec![[0.0_f64; 3]; COLOUR_PREVIEW_COLUMNS];
        let mut counts = vec![0_usize; COLOUR_PREVIEW_COLUMNS];
        let mut first = 0_usize;
        for (sums, count) in &self.hops {
            let count = *count;
            // The bucket of the column's middle sample.
            let middle = first + count / 2;
            let bucket = (((middle + 1) * COLOUR_PREVIEW_COLUMNS - 1) / total).min(COLOUR_PREVIEW_COLUMNS - 1);
            for band in 0..3 { raw[bucket][band] += sums[band]; }
            counts[bucket] += count;
            first += count;
        }
        // The bucket the last column landed in, and every one before it.
        let reached = counts.iter().rposition(|&count| count > 0).map_or(0, |bucket| bucket + 1);
        let reached = if total == self.samples { COLOUR_PREVIEW_COLUMNS } else { reached };
        finish_overview(raw, &counts, self.level, self.hops.len(), reached)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod pack_tests {
    use super::*;

    fn wave(columns: &[(u8, u8, u8, u8)]) -> Waveform {
        Waveform {
            columns: columns.iter().map(|&(low, mid, high, peak)| WaveformColumn { low, mid, high, peak }).collect(),
            columns_per_sec: COLUMNS_PER_SEC,
            overview: Vec::new(),
        }
    }

    const RATES: [u32; 7] = [44_100, 48_000, 32_000, 22_050, 16_000, 11_025, 8_000];

    #[test]
    fn column_boundaries_never_drift_more_than_one_sample_over_five_minutes() {
        for &rate in &RATES {
            // Five minutes of columns: enough to show the ~0.45 s drift #1221
            // reported at 32 kHz, if it were still there.
            let five_minutes = (300.0 * COLUMNS_PER_SEC).round() as u64;
            for k in 0..=five_minutes {
                let actual = column_boundary(k, rate) as f64;
                let expected = k as f64 * f64::from(rate) / COLUMNS_PER_SEC;
                assert!(
                    (actual - expected).abs() <= 1.0,
                    "rate {rate}: column {k} boundary {actual} is more than 1 sample from {expected}"
                );
            }
        }
    }

    #[test]
    fn column_boundaries_are_exact_when_150_divides_the_rate() {
        for &rate in &[44_100_u32, 48_000] {
            let per_column = u64::from(rate) / 150;
            for k in 0..1000_u64 {
                assert_eq!(column_boundary(k, rate), (k * per_column) as usize);
            }
        }
    }

    #[test]
    fn compute_covers_every_sample_with_columns_matching_the_timeline() {
        for &rate in &RATES {
            let n = rate as usize * 5; // 5 s, enough for several columns.
            let samples = vec![0.0_f32; n];
            let w = compute(&samples, rate);
            assert_eq!(w.columns.len(), column_count(n, rate), "rate {rate}: column count");
            let mut consumed = 0_usize;
            for k in 0..w.columns.len() {
                let start = column_boundary(k as u64, rate).min(n);
                let end =
                    if k + 1 == w.columns.len() { n } else { column_boundary((k + 1) as u64, rate).min(n) };
                assert!(end > start, "rate {rate}: column {k} must hold at least one sample");
                assert_eq!(start, consumed, "rate {rate}: column {k} starts right after the previous one");
                consumed = end;
            }
            assert_eq!(consumed, n, "rate {rate}: columns cover every sample with no gap or overlap");
        }
    }

    #[test]
    fn every_column_rule_agrees_for_every_length_at_every_rate() {
        for &rate in &RATES {
            for n in 1..2000_usize {
                let samples: Vec<f32> = (0..n).map(|i| ((i % 97) as f32 / 97.0) - 0.5).collect();
                let whole = compute(&samples, rate);
                let expected = column_count(n, rate);
                assert_eq!(whole.columns.len(), expected, "rate {rate} n {n}: compute");
                let mut builder = Builder::new(rate);
                builder.push(&samples);
                assert_eq!(builder.snapshot(n).columns.len(), expected, "rate {rate} n {n}: snapshot");
                let streamed = builder.finish();
                assert_eq!(streamed.columns.len(), expected, "rate {rate} n {n}: finish");
                assert_eq!(streamed.columns, whole.columns, "rate {rate} n {n}: same columns");
                // No empty column: every one starts before the end.
                let last_start = column_boundary((expected - 1) as u64, rate);
                assert!(last_start < n, "rate {rate} n {n}: last column would be empty");
                // At most one sample of drift against the exact timeline.
                let exact = n as f64 * 150.0 / f64::from(rate);
                assert!(
                    (expected as f64 - exact).abs() < 1.0 + 150.0 / f64::from(rate),
                    "rate {rate} n {n}: {expected} columns vs {exact}"
                );
            }
        }
    }

    #[test]
    fn rates_150_divides_keep_the_fixed_size_columns_for_every_length() {
        for &rate in &[44_100_u32, 48_000] {
            let per = rate as usize / 150;
            for n in 1..2000_usize {
                assert_eq!(column_count(n, rate), n.div_ceil(per), "rate {rate} n {n}");
            }
        }
    }

    #[test]
    fn streaming_and_batch_builders_agree_at_every_rate() {
        for &rate in &RATES {
            // A length and a push size that don't line up with a column.
            let n = rate as usize * 7 + 37;
            let samples: Vec<f32> =
                (0..n).map(|i| (i as f32 * 0.013).sin() * 0.5 + (i as f32 * 0.071).sin() * 0.2).collect();
            let whole = compute(&samples, rate);
            let mut builder = Builder::new(rate);
            for piece in samples.chunks(777) {
                builder.push(piece);
            }
            let streamed = builder.finish();
            assert_eq!(streamed.columns, whole.columns, "rate {rate}: streaming and batch columns agree");
        }
    }

    #[test]
    fn rates_the_old_truncation_shortchanged_get_more_columns_now() {
        // At 32 kHz the old `floor(rate/150)` sizing gave 213-sample columns
        // (150.23 cols/s); five minutes of audio should now resolve to
        // `ceil(duration * 150)` columns, not the shorter truncated count.
        let rate = 32_000_u32;
        let n = rate as usize * 300;
        let w = compute(&vec![0.0_f32; n], rate);
        assert_eq!(w.columns.len(), 45_000, "5 minutes * 150 cols/s, independent of hop truncation");
    }

    #[test]
    fn overview_handles_silence_short_audio_and_impulses() {
        for samples in [vec![], vec![0.0; 2400], vec![1.0]] {
            let w = compute(&samples, 44100);
            assert_eq!(w.overview.len(), 1200);
            assert!(w.overview.iter().flatten().all(|&v| v <= 127));
            if samples.iter().all(|&v| v == 0.0) {
                assert!(w.overview.iter().flatten().all(|&v| v == 0));
            }
        }
        let rate = 12000;
        let steady: Vec<f32> = (0..rate * 4).map(|i| {
            let t = i as f32 / rate as f32;
            0.15 * (2.0 * std::f32::consts::PI * 80.0 * t).sin()
                + 0.1 * (2.0 * std::f32::consts::PI * 800.0 * t).sin()
                + 0.05 * (2.0 * std::f32::consts::PI * 4000.0 * t).sin()
        }).collect();
        let baseline = compute(&steady, rate);
        let mut transient = steady;
        transient[24000] = 1.0;
        let with_peak = compute(&transient, rate);
        let error: usize = baseline.overview.iter().flatten().zip(with_peak.overview.iter().flatten())
            .map(|(&a, &b)| usize::from(a.abs_diff(b))).sum();
        assert!(error < 360, "an isolated peak must not lift the whole overview: {error}");
        assert!(with_peak.columns.iter().any(|c| c.peak == 255), "detail keeps the peak");
    }

    #[test]
    fn the_builder_draws_what_compute_draws_however_the_audio_arrives() {
        let rate = 44_100;
        // Twenty seconds with a loud second half, so the overview has a shape.
        let samples: Vec<f32> = (0..rate * 20).map(|i| {
            let t = i as f32 / rate as f32;
            let gain = if t < 10.0 { 0.1 } else { 0.6 };
            gain * ((2.0 * std::f32::consts::PI * 90.0 * t).sin() + 0.3 * (2.0 * std::f32::consts::PI * 5000.0 * t).sin())
        }).collect();
        let whole = compute(&samples, rate as u32);
        let mut builder = Builder::new(rate as u32);
        // Packet-sized pieces that do not line up with the columns.
        for piece in samples.chunks(1_152) { builder.push(piece); }
        assert_eq!(builder.samples(), samples.len());
        assert!((builder.peak() - samples.iter().fold(0.0_f32, |p, s| p.max(s.abs()))).abs() < f32::EPSILON);
        let streamed = builder.finish();
        assert_eq!(streamed.columns, whole.columns, "detail columns are exact");
        assert_eq!(streamed.overview.len(), COLOUR_PREVIEW_COLUMNS);
        let off: usize = streamed.overview.iter().flatten().zip(whole.overview.iter().flatten())
            .map(|(&a, &b)| usize::from(a.abs_diff(b))).sum();
        assert!(off <= 3 * COLOUR_PREVIEW_COLUMNS / 50, "the overview stays within rounding of compute's: {off}");
        assert_eq!(Builder::new(rate as u32).finish().columns, []);
    }

    #[test]
    fn a_snapshot_draws_the_heard_part_at_the_finished_scale() {
        let rate = 44_100;
        let samples: Vec<f32> = (0..rate * 20).map(|i| {
            let t = i as f32 / rate as f32;
            0.4 * (2.0 * std::f32::consts::PI * 90.0 * t).sin() + 0.1 * (2.0 * std::f32::consts::PI * 5000.0 * t).sin()
        }).collect();
        let mut builder = Builder::new(rate as u32);
        let empty = builder.snapshot(samples.len());
        assert_eq!(empty.columns.len(), 20 * 150, "nothing heard is a silent track of the whole length");
        assert!(empty.overview.iter().flatten().all(|&v| v == 0));

        let (heard, rest) = samples.split_at(samples.len() / 4);
        for piece in heard.chunks(1_152) { builder.push(piece); }
        let quarter = builder.snapshot(samples.len());
        for piece in rest.chunks(1_152) { builder.push(piece); }
        let finished = builder.finish();

        assert_eq!(quarter.columns.len(), finished.columns.len(), "laid out over the whole track");
        let closed = heard.len() / (rate as usize / 150);
        assert_eq!(quarter.columns[..closed], finished.columns[..closed], "the heard columns are the finished ones");
        assert!(quarter.columns[closed..].iter().all(|c| *c == WaveformColumn::default()), "the rest is still blank");
        // A steady tone levels the same on a quarter as on the whole, so the
        // heard quarter of the overview is not scaled up to fill the strip.
        let off: usize = quarter.overview[10..290].iter().flatten().zip(finished.overview[10..290].iter().flatten())
            .map(|(&a, &b)| usize::from(a.abs_diff(b))).sum();
        assert!(off <= 3 * 280 / 10, "the heard quarter is drawn at the finished level: {off}");
        assert!(quarter.overview[310..].iter().flatten().all(|&v| v == 0), "and nothing past it");
    }

    #[test]
    fn reduction_keeps_the_loudest_column_of_each_span() {
        let w = wave(&[(0, 0, 0, 10), (0, 0, 0, 200), (0, 0, 0, 30), (0, 0, 0, 40)]);
        let r = w.reduced(2);
        assert_eq!(r.iter().map(|c| c.peak).collect::<Vec<_>>(), vec![200, 40]);
        assert_eq!(w.reduced(0), [] as [WaveformColumn; 0]);
        assert_eq!(w.reduced(8).len(), 8, "more buckets than columns still yields every bucket");
    }

    #[test]
    fn previews_have_rekordbox_s_column_counts_and_bit_layouts() {
        let w = wave(&[(255, 0, 0, 255), (0, 255, 0, 128), (0, 0, 255, 8)]);
        assert_eq!(w.pack_preview().len(), PREVIEW_COLUMNS);
        assert_eq!(w.pack_tiny().len(), TINY_COLUMNS);
        assert_eq!(w.pack_colour_preview().len(), COLOUR_PREVIEW_COLUMNS * 6);
        assert_eq!(w.pack_detail().len(), 3);
        assert_eq!(w.pack_colour_detail().len(), 6);
        // Height fills five bits; whiteness three; nothing overflows.
        assert_eq!(w.pack_detail()[0], 0b000_11111);
        assert_eq!(w.pack_detail()[2], 0b111_00001);
        assert!(w.pack_tiny().iter().all(|&b| b < 16));
        // The bass column is blue, the mid amber, the high white.
        let words: Vec<u16> = w.pack_colour_detail().chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        let rgb = |v: u16| ((v >> 13) & 7, (v >> 10) & 7, (v >> 7) & 7);
        assert_eq!(rgb(words[0]), (0, 0, 7));
        assert_eq!(rgb(words[1]), (7, 4, 0));
        assert_eq!(rgb(words[2]), (7, 7, 7));
        assert!(words.iter().all(|v| v.trailing_zeros() >= 2), "the low two bits are unused");
        let colour = w.pack_colour_preview();
        assert!(colour.chunks_exact(6).all(|c| c[3] < 128 && c[4] < 128 && c[5] < 128), "colour channels stay within seven bits");
        assert_eq!(colour[0], 255, "height uses the whole byte");
    }
}
