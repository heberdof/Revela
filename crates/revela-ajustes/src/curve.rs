//! The point curves: one for all channels and one per channel, over perceptual brightness
//! (0 black, 1 white).

/// A curve by its points, in order of x. No points means the straight line (nothing changes).
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct Curve(pub Vec<[f32; 2]>);

impl Curve {
    pub fn is_identity(&self) -> bool {
        self.0.is_empty()
    }

    /// The points to draw and drag: the curve's own, or the two ends of the straight line.
    pub fn points(&self) -> Vec<[f32; 2]> {
        if self.0.len() < 2 {
            vec![[0.0, 0.0], [1.0, 1.0]]
        } else {
            self.0.clone()
        }
    }

    /// The curve sampled at `n` evenly spaced x from 0 to 1. Between points it follows a
    /// monotone cubic (Fritsch and Carlson, "Monotone Piecewise Cubic Interpolation", 1980),
    /// which never overshoots: a rising run of points makes a rising curve. Outside the first
    /// and last point it stays flat.
    pub fn sample(&self, n: usize) -> Vec<f32> {
        let mut p = self.points();
        p.sort_by(|a, b| a[0].total_cmp(&b[0]));
        p.dedup_by(|a, b| (a[0] - b[0]).abs() < 1e-6);
        let k = p.len();
        if k < 2 {
            return (0..n).map(|i| i as f32 / (n - 1) as f32).collect();
        }
        let d: Vec<f32> = p
            .windows(2)
            .map(|w| (w[1][1] - w[0][1]) / (w[1][0] - w[0][0]))
            .collect();
        let mut m = vec![0.0f32; k];
        m[0] = d[0];
        m[k - 1] = d[k - 2];
        for i in 1..k - 1 {
            m[i] = if d[i - 1] * d[i] > 0.0 {
                (d[i - 1] + d[i]) / 2.0
            } else {
                0.0
            };
        }
        for i in 0..k - 1 {
            if d[i] == 0.0 {
                m[i] = 0.0;
                m[i + 1] = 0.0;
                continue;
            }
            let (a, b) = (m[i] / d[i], m[i + 1] / d[i]);
            let s = a * a + b * b;
            if s > 9.0 {
                let t = 3.0 / s.sqrt();
                m[i] = t * a * d[i];
                m[i + 1] = t * b * d[i];
            }
        }
        (0..n)
            .map(|j| {
                let x = j as f32 / (n - 1) as f32;
                if x <= p[0][0] {
                    return p[0][1];
                }
                if x >= p[k - 1][0] {
                    return p[k - 1][1];
                }
                let i = p.windows(2).position(|w| x <= w[1][0]).unwrap_or(k - 2);
                let h = p[i + 1][0] - p[i][0];
                let t = (x - p[i][0]) / h;
                let (t2, t3) = (t * t, t * t * t);
                (2.0 * t3 - 3.0 * t2 + 1.0) * p[i][1]
                    + (t3 - 2.0 * t2 + t) * h * m[i]
                    + (-2.0 * t3 + 3.0 * t2) * p[i + 1][1]
                    + (t3 - t2) * h * m[i + 1]
            })
            .collect()
    }
}

/// The four curves of a photo.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Curves {
    pub all: Curve,
    pub red: Curve,
    pub green: Curve,
    pub blue: Curve,
}

impl Curves {
    pub fn is_identity(&self) -> bool {
        [&self.all, &self.red, &self.green, &self.blue]
            .iter()
            .all(|c| c.is_identity())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_points_is_the_straight_line() {
        let s = Curve::default().sample(5);
        assert_eq!(s, vec![0.0, 0.25, 0.5, 0.75, 1.0]);
    }

    #[test]
    fn the_curve_goes_through_its_points_and_never_overshoots() {
        let c = Curve(vec![[0.0, 0.0], [0.25, 0.15], [0.75, 0.85], [1.0, 1.0]]);
        let s = c.sample(257);
        assert!((s[64] - 0.15).abs() < 1e-4 && (s[192] - 0.85).abs() < 1e-4);
        assert!(
            s.windows(2).all(|w| w[1] >= w[0] - 1e-6),
            "rising points, rising curve"
        );
        assert!(s.iter().all(|&v| (0.0..=1.0).contains(&v)));
    }

    #[test]
    fn ends_can_move_and_points_can_come_in_any_order() {
        // A faded black and a softer white, given out of order.
        let c = Curve(vec![[1.0, 0.9], [0.0, 0.1]]);
        let s = c.sample(3);
        assert!((s[0] - 0.1).abs() < 1e-6 && (s[2] - 0.9).abs() < 1e-6 && (s[1] - 0.5).abs() < 1e-6);
        // Flat outside the first and last point.
        let inner = Curve(vec![[0.2, 0.3], [0.8, 0.7]]).sample(11);
        assert_eq!((inner[0], inner[10]), (0.3, 0.7));
    }
}
