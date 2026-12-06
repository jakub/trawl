// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#[derive(Debug, Clone, PartialEq)]
pub struct SparkPath {
    pub line: String,
    pub fill: String,
}

#[must_use]
pub fn spark_path(data: &[u64], w: f64, h: f64) -> Option<SparkPath> {
    if data.len() < 2 {
        return None;
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "a sample value scales into an SVG coordinate rounded to two decimals, which is coarser than the f64 precision lost past 2^53"
    )]
    let max = data.iter().copied().max().unwrap_or(0).max(1) as f64;
    #[expect(
        clippy::cast_precision_loss,
        reason = "data.len() is a sample count, far below 2^53"
    )]
    let last_idx = (data.len() - 1) as f64;

    let pts: Vec<String> = data
        .iter()
        .enumerate()
        .map(|(i, v)| {
            #[expect(
                clippy::cast_precision_loss,
                reason = "i indexes data, whose length is far below 2^53"
            )]
            let x = (i as f64 / last_idx) * w;
            #[expect(
                clippy::cast_precision_loss,
                reason = "a sample value scales into an SVG coordinate rounded to two decimals, which is coarser than the f64 precision lost past 2^53"
            )]
            let y = h - (*v as f64 / max) * (h - 2.0) - 1.0;
            format!("{x:.2},{y:.2}")
        })
        .collect();
    let line = pts.join(" ");
    let fill = format!("0,{h} {line} {w},{h}");
    Some(SparkPath { line, fill })
}

#[cfg(test)]
mod tests {
    use super::spark_path;

    fn ys(line: &str) -> Vec<f64> {
        line.split(' ')
            .map(|pt| pt.split(',').nth(1).unwrap().parse().unwrap())
            .collect()
    }

    fn xs(line: &str) -> Vec<f64> {
        line.split(' ')
            .map(|pt| pt.split(',').next().unwrap().parse().unwrap())
            .collect()
    }

    #[test]
    fn degenerate_inputs_yield_none() {
        assert_eq!(spark_path(&[], 120.0, 22.0), None);
        assert_eq!(spark_path(&[5], 120.0, 22.0), None);
    }

    #[test]
    fn all_zero_series_draws_a_flat_bottom_line() {
        let p = spark_path(&[0, 0, 0], 120.0, 22.0).unwrap();
        let ys = ys(&p.line);
        assert!(ys.iter().all(|y| (*y - 21.0).abs() < f64::EPSILON));
    }

    #[test]
    fn all_equal_series_draws_a_flat_top_line() {
        let p = spark_path(&[7, 7, 7, 7], 120.0, 22.0).unwrap();
        let ys = ys(&p.line);
        assert!(ys.iter().all(|y| (*y - 1.0).abs() < f64::EPSILON));
    }

    #[test]
    fn scaling_is_monotonic_and_x_spans_the_width() {
        let p = spark_path(&[1, 2, 4], 100.0, 20.0).unwrap();
        let ys = ys(&p.line);
        assert!(ys[0] > ys[1] && ys[1] > ys[2]);
        let xs = xs(&p.line);
        assert!((xs[0] - 0.0).abs() < f64::EPSILON);
        assert!((xs[2] - 100.0).abs() < f64::EPSILON);
    }

    #[test]
    fn fill_closes_the_polygon_along_the_baseline() {
        let p = spark_path(&[1, 2], 100.0, 20.0).unwrap();
        assert!(p.fill.starts_with("0,20 "));
        assert!(p.fill.ends_with(" 100,20"));
        assert!(p.fill.contains(&p.line));
    }
}
