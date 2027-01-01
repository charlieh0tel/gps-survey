//! Means and their intervals, of offsets north, east and up.

/// Student's t for 95 % intervals, for 1 degree of freedom and up.  The
/// last serves for any more: it is at most 4 % wide.
const STUDENT_95: [f64; 30] = [
    12.706, 4.303, 3.182, 2.776, 2.571, 2.447, 2.365, 2.306, 2.262, 2.228, 2.201, 2.179, 2.160,
    2.145, 2.131, 2.120, 2.110, 2.101, 2.093, 2.086, 2.080, 2.074, 2.069, 2.064, 2.060, 2.056,
    2.052, 2.048, 2.045, 2.042,
];

/// An array of what `of` gives for north, east and up.
pub(crate) fn each(of: impl FnMut(usize) -> f64) -> [f64; 3] {
    [0, 1, 2].map(of)
}

/// The mean, of one or more.
pub(crate) fn mean(offsets: &[[f64; 3]]) -> [f64; 3] {
    each(|axis| offsets.iter().map(|offset| offset[axis]).sum::<f64>() / offsets.len() as f64)
}

/// The sample standard deviations, of two or more.
pub(crate) fn deviation(offsets: &[[f64; 3]]) -> [f64; 3] {
    let mean = mean(offsets);
    each(|axis| {
        let squares: f64 = offsets
            .iter()
            .map(|offset| (offset[axis] - mean[axis]).powi(2))
            .sum();
        (squares / (offsets.len() - 1) as f64).sqrt()
    })
}

/// Half the 95 % intervals of the mean of independent blocks, if there are
/// two or more.
pub(crate) fn interval(blocks: &[[f64; 3]]) -> Option<[f64; 3]> {
    if blocks.len() < 2 {
        return None;
    }
    let freedom = (blocks.len() - 1).min(STUDENT_95.len());
    let factor = STUDENT_95[freedom - 1] / (blocks.len() as f64).sqrt();
    let deviation = deviation(blocks);
    Some(each(|axis| factor * deviation[axis]))
}
