use crate::ivf::percentile_u64;
use serde::Serialize;

#[derive(Serialize)]
pub struct Distribution {
    count: usize,
    min_us: Option<u64>,
    p50_us: Option<u64>,
    p95_us: Option<u64>,
    max_us: Option<u64>,
}

pub fn distribution(mut samples: Vec<u64>) -> Distribution {
    samples.sort_unstable();
    Distribution {
        count: samples.len(),
        min_us: samples.first().copied(),
        p50_us: percentile_u64(&samples, 50),
        p95_us: percentile_u64(&samples, 95),
        max_us: samples.last().copied(),
    }
}
