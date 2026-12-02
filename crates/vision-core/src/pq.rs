//! Product quantization for shared image/text embeddings. Codes approximate the
//! original vector's inner product; decoded vectors are deliberately not normalized.
use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Deserializer, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Debug, Serialize)]
pub struct ProductQuantizer {
    dimension: usize,
    subquantizers: usize,
    centroid_count: usize,
    codebooks: Vec<f32>,
}

impl<'de> Deserialize<'de> for ProductQuantizer {
    fn deserialize<T: Deserializer<'de>>(deserializer: T) -> std::result::Result<Self, T::Error> {
        #[derive(Deserialize)]
        struct StoredQuantizer {
            dimension: usize,
            subquantizers: usize,
            centroid_count: usize,
            codebooks: Vec<f32>,
        }
        let stored = StoredQuantizer::deserialize(deserializer)?;
        let quantizer = Self {
            dimension: stored.dimension,
            subquantizers: stored.subquantizers,
            centroid_count: stored.centroid_count,
            codebooks: stored.codebooks,
        };
        quantizer.validate().map_err(serde::de::Error::custom)?;
        Ok(quantizer)
    }
}

impl ProductQuantizer {
    /// Trains independent subspaces with a fixed, uniformly spaced initialization.
    /// Training borrows the sample bank and uses at most eight scoped workers.
    pub fn train(samples: &[Vec<f32>], subquantizers: usize, iterations: usize) -> Result<Self> {
        Self::train_cancellable(samples, subquantizers, iterations, &AtomicBool::new(false))
    }

    pub fn train_cancellable(
        samples: &[Vec<f32>],
        subquantizers: usize,
        iterations: usize,
        cancel: &AtomicBool,
    ) -> Result<Self> {
        if cancel.load(Ordering::Relaxed) {
            bail!("PQ training cancelled");
        }
        let dimension = samples.first().map_or(0, Vec::len);
        if dimension == 0 || subquantizers == 0 || !dimension.is_multiple_of(subquantizers) {
            bail!("PQ dimension must be positive and divisible by the code size");
        }
        if iterations == 0 {
            bail!("PQ training requires at least one Lloyd iteration");
        }
        if samples.iter().any(|sample| {
            sample.len() != dimension || sample.iter().any(|value| !value.is_finite())
        }) {
            bail!("PQ samples have inconsistent dimensions or nonfinite coordinates");
        }
        let centroid_count = samples.len().min(256);
        let subdimension = dimension / subquantizers;
        let book_size = centroid_count * subdimension;
        let mut codebooks = vec![
            0.0;
            dimension
                .checked_mul(centroid_count)
                .ok_or_else(|| anyhow!("PQ codebook size overflow"))?
        ];
        let workers = std::thread::available_parallelism()
            .map_or(1, |count| count.get())
            .min(8)
            .min(subquantizers);
        let spaces_per_worker = subquantizers.div_ceil(workers);
        std::thread::scope(|scope| -> Result<()> {
            let mut handles = Vec::new();
            for (block, books) in codebooks
                .chunks_mut(spaces_per_worker * book_size)
                .enumerate()
            {
                handles.push(scope.spawn(move || -> Result<()> {
                    for (local, book) in books.chunks_mut(book_size).enumerate() {
                        let subspace = block * spaces_per_worker + local;
                        train_subspace(samples, subspace, subdimension, iterations, book, cancel)?;
                    }
                    Ok(())
                }));
            }
            for worker in handles {
                worker
                    .join()
                    .map_err(|_| anyhow!("PQ training worker panicked"))??;
            }
            Ok(())
        })?;
        let quantizer = Self {
            dimension,
            subquantizers,
            centroid_count,
            codebooks,
        };
        quantizer.validate()?;
        Ok(quantizer)
    }

    pub fn encode(&self, vector: &[f32]) -> Result<Vec<u8>> {
        self.validate_vector(vector)?;
        let subdimension = self.dimension / self.subquantizers;
        let book_size = self.centroid_count * subdimension;
        let mut code = Vec::with_capacity(self.subquantizers);
        for (sample, book) in vector
            .chunks_exact(subdimension)
            .zip(self.codebooks.chunks_exact(book_size))
        {
            let (index, distance) = nearest(sample, book);
            if !distance.is_finite() {
                bail!("PQ distance overflow");
            }
            code.push(index as u8);
        }
        Ok(code)
    }

    /// Despite the conventional ADC name, entries are inner products, not L2
    /// distances. The caller compares normalized queries to unnormalized PQ reconstructions.
    pub fn distance_table(&self, query: &[f32]) -> Result<Vec<f32>> {
        self.validate_vector(query)?;
        let subdimension = self.dimension / self.subquantizers;
        let book_size = self.centroid_count * subdimension;
        let mut table = Vec::with_capacity(self.subquantizers * self.centroid_count);
        for (part, book) in query
            .chunks_exact(subdimension)
            .zip(self.codebooks.chunks_exact(book_size))
        {
            for centroid in book.chunks_exact(subdimension) {
                let dot = inner_product(part, centroid);
                if !dot.is_finite() {
                    bail!("PQ lookup inner product overflow");
                }
                table.push(dot);
            }
        }
        Ok(table)
    }

    /// Same [subspace][centroid] layout as `distance_table`. Passing a code and
    /// this table to `score` yields its decoded vector's squared norm.
    pub fn squared_norm_table(&self) -> Result<Vec<f32>> {
        self.validate()?;
        let subdimension = self.dimension / self.subquantizers;
        let mut table = Vec::with_capacity(self.subquantizers * self.centroid_count);
        for centroid in self.codebooks.chunks_exact(subdimension) {
            let norm = inner_product(centroid, centroid);
            if !norm.is_finite() {
                bail!("PQ centroid squared norm overflow");
            }
            table.push(norm);
        }
        Ok(table)
    }

    pub fn score(&self, code: &[u8], table: &[f32]) -> Result<f32> {
        if code.len() != self.subquantizers
            || table.len() != self.subquantizers * self.centroid_count
        {
            bail!("PQ code or lookup table has the wrong length");
        }
        let mut score = 0.0;
        for (index, &centroid) in code.iter().enumerate() {
            if centroid as usize >= self.centroid_count {
                bail!("PQ code references an invalid centroid");
            }
            let value = table[index * self.centroid_count + centroid as usize];
            if !value.is_finite() {
                bail!("PQ lookup table contains a nonfinite selected value");
            }
            score += value;
        }
        if !score.is_finite() {
            bail!("PQ score overflow");
        }
        Ok(score)
    }

    pub fn decode(&self, code: &[u8]) -> Result<Vec<f32>> {
        if code.len() != self.subquantizers {
            bail!("PQ code has the wrong length");
        }
        let subdimension = self.dimension / self.subquantizers;
        let mut vector = Vec::with_capacity(self.dimension);
        for (index, &centroid) in code.iter().enumerate() {
            if centroid as usize >= self.centroid_count {
                bail!("PQ code references an invalid centroid");
            }
            let start = (index * self.centroid_count + centroid as usize) * subdimension;
            vector.extend_from_slice(&self.codebooks[start..start + subdimension]);
        }
        Ok(vector)
    }

    pub fn dimension(&self) -> usize {
        self.dimension
    }

    pub fn code_size(&self) -> usize {
        self.subquantizers
    }

    pub fn centroid_count(&self) -> usize {
        self.centroid_count
    }

    fn validate_vector(&self, vector: &[f32]) -> Result<()> {
        if vector.len() != self.dimension || vector.iter().any(|value| !value.is_finite()) {
            bail!("PQ vector has the wrong dimension or nonfinite coordinates");
        }
        Ok(())
    }

    fn validate(&self) -> Result<()> {
        if self.dimension == 0
            || self.subquantizers == 0
            || !self.dimension.is_multiple_of(self.subquantizers)
            || self.centroid_count == 0
            || self.centroid_count > 256
            || self.dimension.checked_mul(self.centroid_count) != Some(self.codebooks.len())
            || self.codebooks.iter().any(|value| !value.is_finite())
        {
            bail!("invalid PQ codebook shape or coordinates");
        }
        Ok(())
    }
}

fn train_subspace(
    samples: &[Vec<f32>],
    subspace: usize,
    subdimension: usize,
    iterations: usize,
    book: &mut [f32],
    cancel: &AtomicBool,
) -> Result<()> {
    let count = samples.len();
    let clusters = book.len() / subdimension;
    let offset = subspace * subdimension;
    let seed = 0x9e37_79b9_7f4a_7c15u64.wrapping_mul(subspace as u64 + 1);
    let start = (seed % count as u64) as usize;
    for (index, centroid) in book.chunks_mut(subdimension).enumerate() {
        let source = (start + index * count / clusters) % count;
        centroid.copy_from_slice(&samples[source][offset..offset + subdimension]);
    }
    let mut assignment = vec![usize::MAX; count];
    let mut errors = vec![0.0f32; count];
    let mut sums = vec![0.0f64; book.len()];
    let mut sizes = vec![0usize; clusters];
    for _ in 0..iterations {
        if cancel.load(Ordering::Relaxed) {
            bail!("PQ training cancelled");
        }
        sums.fill(0.0);
        sizes.fill(0);
        let mut changed = false;
        for (index, sample) in samples.iter().enumerate() {
            if index % 256 == 0 && cancel.load(Ordering::Relaxed) {
                bail!("PQ training cancelled");
            }
            let part = &sample[offset..offset + subdimension];
            let (cluster, distance) = nearest(part, book);
            if !distance.is_finite() {
                bail!("PQ training distance overflow");
            }
            changed |= assignment[index] != cluster;
            assignment[index] = cluster;
            errors[index] = distance;
            sizes[cluster] += 1;
            for (sum, &value) in sums[cluster * subdimension..(cluster + 1) * subdimension]
                .iter_mut()
                .zip(part)
            {
                *sum += value as f64;
            }
        }
        if !changed {
            break;
        }
        for (cluster, centroid) in book.chunks_mut(subdimension).enumerate() {
            if sizes[cluster] == 0 {
                // Re-seed empty clusters with distinct worst-reconstructed points.
                let worst = errors
                    .iter()
                    .enumerate()
                    .max_by(|left, right| {
                        left.1.total_cmp(right.1).then_with(|| right.0.cmp(&left.0))
                    })
                    .unwrap()
                    .0;
                centroid.copy_from_slice(&samples[worst][offset..offset + subdimension]);
                errors[worst] = -1.0;
            } else {
                for (coordinate, value) in centroid.iter_mut().enumerate() {
                    *value =
                        (sums[cluster * subdimension + coordinate] / sizes[cluster] as f64) as f32;
                }
            }
        }
    }
    Ok(())
}

fn nearest(vector: &[f32], book: &[f32]) -> (usize, f32) {
    let mut best = (0, f32::INFINITY);
    for (index, centroid) in book.chunks_exact(vector.len()).enumerate() {
        let distance = squared_distance(vector, centroid);
        if distance < best.1 {
            best = (index, distance);
        }
    }
    best
}

fn squared_distance(left: &[f32], right: &[f32]) -> f32 {
    let mut sums = [0.0f32; 4];
    let groups = left.len() / 4 * 4;
    for index in (0..groups).step_by(4) {
        for lane in 0..4 {
            let delta = left[index + lane] - right[index + lane];
            sums[lane] += delta * delta;
        }
    }
    let mut sum = (sums[0] + sums[1]) + (sums[2] + sums[3]);
    for index in groups..left.len() {
        let delta = left[index] - right[index];
        sum += delta * delta;
    }
    sum
}

fn inner_product(left: &[f32], right: &[f32]) -> f32 {
    let mut sums = [0.0f32; 4];
    let groups = left.len() / 4 * 4;
    for index in (0..groups).step_by(4) {
        for lane in 0..4 {
            sums[lane] += left[index + lane] * right[index + lane];
        }
    }
    let mut sum = (sums[0] + sums[1]) + (sums[2] + sums[3]);
    for index in groups..left.len() {
        sum += left[index] * right[index];
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pq_norm_lookup_matches_decode_squared_norm_and_serde_restoration() {
        let samples = vec![
            vec![1.25, -0.75, 2.0, -4.0],
            vec![-2.0, 0.5, 1.5, -0.25],
            vec![0.0; 4],
        ];
        let pq = ProductQuantizer::train(&samples, 2, 3).unwrap();
        let table = pq.squared_norm_table().unwrap();
        assert_eq!(table.len(), pq.code_size() * pq.centroid_count());
        let restored: ProductQuantizer =
            serde_json::from_str(&serde_json::to_string(&pq).unwrap()).unwrap();
        assert_eq!(table, restored.squared_norm_table().unwrap());
        for sample in samples {
            let code = pq.encode(&sample).unwrap();
            let decoded = pq.decode(&code).unwrap();
            let expected = decoded.iter().map(|value| value * value).sum::<f32>();
            assert!((pq.score(&code, &table).unwrap() - expected).abs() < 1e-6);
            assert!(
                (restored
                    .score(&code, &restored.squared_norm_table().unwrap())
                    .unwrap()
                    - expected)
                    .abs()
                    < 1e-6
            );
        }
    }

    #[test]
    fn pq_norm_lookup_allows_zero_and_rejects_invalid_codebooks() {
        let zero = ProductQuantizer::train(&[vec![0.0; 4]], 2, 1).unwrap();
        let table = zero.squared_norm_table().unwrap();
        assert_eq!(zero.score(&[0, 0], &table).unwrap(), 0.0);
        let invalid = ProductQuantizer {
            dimension: 4,
            subquantizers: 2,
            centroid_count: 1,
            codebooks: vec![0.0],
        };
        assert!(invalid.squared_norm_table().is_err());
    }

    #[test]
    fn pq_training_honors_cancellation_before_work() {
        let cancel = AtomicBool::new(true);
        let error =
            ProductQuantizer::train_cancellable(&[vec![1.0, 0.0], vec![0.0, 1.0]], 1, 3, &cancel)
                .unwrap_err();
        assert!(error.to_string().contains("cancel"));
    }

    #[test]
    fn pq_round_trip_and_lookup_equal_reconstructed_inner_product() {
        let samples = vec![
            vec![1.0, 0.0, 0.5, 0.5],
            vec![0.0, 1.0, -0.5, 0.5],
            vec![-1.0, 0.0, 0.5, -0.5],
        ];
        let quantizer = ProductQuantizer::train(&samples, 2, 4).unwrap();
        assert_eq!(
            (
                quantizer.dimension(),
                quantizer.code_size(),
                quantizer.centroid_count()
            ),
            (4, 2, 3)
        );
        let query = [0.7, 0.1, 0.4, -0.2];
        let table = quantizer.distance_table(&query).unwrap();
        for sample in &samples {
            let code = quantizer.encode(sample).unwrap();
            assert_eq!(code.len(), 2);
            let decoded = quantizer.decode(&code).unwrap();
            assert_eq!(&decoded, sample);
            let expected: f32 = decoded
                .iter()
                .zip(query)
                .map(|(left, right)| left * right)
                .sum();
            assert!((quantizer.score(&code, &table).unwrap() - expected).abs() < 1e-6);
        }
    }

    #[test]
    fn pq_preserves_obvious_group_ranking_with_more_samples_than_centroids() {
        let samples: Vec<Vec<f32>> = (0..300)
            .map(|index| {
                let sign = if index % 2 == 0 { 1.0 } else { -1.0 };
                let small = (index as f32 * 0.123).sin() * 0.04;
                let norm = (1.0 + small * small).sqrt();
                vec![sign / norm, small / norm, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]
            })
            .collect();
        let quantizer = ProductQuantizer::train(&samples, 4, 3).unwrap();
        assert_eq!(quantizer.centroid_count(), 256);
        let table = quantizer
            .distance_table(&[1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0])
            .unwrap();
        for (index, vector) in samples.iter().enumerate() {
            let score = quantizer
                .score(&quantizer.encode(vector).unwrap(), &table)
                .unwrap();
            assert!(if index % 2 == 0 {
                score > 0.99
            } else {
                score < -0.99
            });
        }
    }

    #[test]
    fn pq_rejects_invalid_dimensions_values_codes_and_tables() {
        assert!(ProductQuantizer::train(&[], 2, 1).is_err());
        assert!(ProductQuantizer::train(&[vec![]], 1, 1).is_err());
        assert!(ProductQuantizer::train(&[vec![1.0, 2.0]], 0, 1).is_err());
        assert!(ProductQuantizer::train(&[vec![1.0, 2.0, 3.0]], 2, 1).is_err());
        assert!(ProductQuantizer::train(&[vec![1.0], vec![1.0, 2.0]], 1, 1).is_err());
        assert!(ProductQuantizer::train(&[vec![f32::NAN]], 1, 1).is_err());
        assert!(ProductQuantizer::train(&[vec![1.0]], 1, 0).is_err());
        let quantizer = ProductQuantizer::train(&[vec![1.0, 0.0], vec![0.0, 1.0]], 1, 2).unwrap();
        assert!(quantizer.encode(&[1.0]).is_err());
        assert!(quantizer.encode(&[f32::INFINITY, 0.0]).is_err());
        assert!(quantizer.distance_table(&[1.0]).is_err());
        assert!(quantizer.distance_table(&[f32::NAN, 0.0]).is_err());
        let table = quantizer.distance_table(&[1.0, 0.0]).unwrap();
        assert!(quantizer.decode(&[]).is_err());
        assert!(quantizer.decode(&[2]).is_err());
        assert!(quantizer.score(&[2], &table).is_err());
        assert!(quantizer.score(&[0], &[]).is_err());
        assert!(quantizer.score(&[0], &[f32::NAN, f32::NAN]).is_err());
    }

    #[test]
    fn pq_serde_restoration_and_training_are_deterministic() {
        let samples = vec![
            vec![1.0, 0.0, 0.0, 0.0],
            vec![0.0, 1.0, 0.0, 0.0],
            vec![0.0, 0.0, 1.0, 0.0],
        ];
        let first = ProductQuantizer::train(&samples, 2, 3).unwrap();
        let second = ProductQuantizer::train(&samples, 2, 3).unwrap();
        let encoded = serde_json::to_string(&first).unwrap();
        assert_eq!(encoded, serde_json::to_string(&second).unwrap());
        let restored: ProductQuantizer = serde_json::from_str(&encoded).unwrap();
        assert_eq!(
            first.encode(&samples[1]).unwrap(),
            restored.encode(&samples[1]).unwrap()
        );
        assert_eq!(
            first.distance_table(&samples[0]).unwrap(),
            restored.distance_table(&samples[0]).unwrap()
        );
        assert!(serde_json::from_str::<ProductQuantizer>(
            r#"{"dimension":4,"subquantizers":2,"centroid_count":2,"codebooks":[0.0]}"#
        )
        .is_err());
    }
}
