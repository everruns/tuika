//! ChartSpec v1. Keep both definitions and chart_cases.json in sync.
//! <https://github.com/everruns/channelkit/blob/main/crates/channelkit/src/chart_spec.rs>
//! <https://github.com/everruns/tuika/blob/main/crates/tuika-charts/src/chart_spec.rs>
use serde::{Deserialize, Serialize};

/// Portable chart document. Validate after deserializing or editing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChartSpec {
    pub version: SpecVersion,
    pub title: String,
    pub x: SpecX,
    #[serde(default)]
    pub y: SpecY,
    pub series: Vec<SpecSeries>,
    #[serde(default)]
    pub stack: SpecStack,
    #[serde(default)]
    pub orientation: SpecOrientation,
    #[serde(default)]
    pub references: Vec<SpecReference>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SpecVersion {
    #[serde(rename = "1")]
    V1,
}

/// Shared sample positions. Category positions are zero-based.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum SpecX {
    Category { labels: Vec<String> },
    Numeric { values: Vec<f64> },
}

/// Optional explicit domain must contain all plotted values and references.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SpecY {
    pub title: Option<String>,
    pub domain: Option<[f64; 2]>,
    pub unit: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpecSeries {
    #[serde(rename = "type")]
    pub kind: SpecKind,
    pub name: String,
    pub values: Vec<f64>,
    /// Required for bands, absent otherwise.
    #[serde(default)]
    pub lower: Option<Vec<f64>>,
    #[serde(default)]
    pub markers: bool,
    #[serde(default)]
    pub dashed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpecKind {
    Line,
    Area,
    Bar,
    Scatter,
    Step,
    Band,
    Donut,
    Gauge,
    Sparkline,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpecStack {
    #[default]
    None,
    Normal,
    Percent,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpecOrientation {
    #[default]
    Vertical,
    Horizontal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpecAxis {
    X,
    Y,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpecReference {
    pub axis: SpecAxis,
    pub value: f64,
    pub label: String,
    #[serde(default)]
    pub dashed: bool,
}

fn valid_text(s: &str, max: usize) -> bool {
    !s.trim().is_empty()
        && s.chars().count() <= max
        && !s
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}'))
}
fn valid_number(v: f64) -> bool {
    v.is_finite() && (v == 0. || (1e-12..=1e12).contains(&v.abs()))
}

impl ChartSpec {
    /// Parse JSON and reject unknown fields, unsupported versions or invalid geometry.
    /// Hosts should bound input bytes before parsing untrusted documents.
    pub fn parse(json: &str) -> Result<Self, &'static str> {
        let spec: Self = serde_json::from_str(json).map_err(|_| "invalid chart JSON")?;
        spec.validate()?;
        Ok(spec)
    }

    /// Reject ambiguous combinations before any renderer indexes the data.
    pub fn validate(&self) -> Result<(), &'static str> {
        use SpecKind::*;
        let n = match &self.x {
            SpecX::Category { labels } => {
                if labels.len() > 64
                    || labels
                        .iter()
                        .enumerate()
                        .any(|(i, l)| !valid_text(l, 40) || labels[..i].contains(l))
                {
                    return Err("invalid categories");
                }
                labels.len()
            }
            SpecX::Numeric { values } => {
                if values.len() > 64
                    || values.iter().any(|v| !valid_number(*v))
                    || values.windows(2).any(|w| w[0] >= w[1])
                {
                    return Err("invalid positions");
                }
                values.len()
            }
        };
        if n == 0
            || !(1..=6).contains(&self.series.len())
            || self.references.len() > 4
            || !valid_text(&self.title, 100)
            || self.y.title.as_ref().is_some_and(|t| !valid_text(t, 40))
            || self.y.unit.as_ref().is_some_and(|t| !valid_text(t, 12))
        {
            return Err("invalid chart dimensions or labels");
        }
        let percent = self.stack == SpecStack::Percent;
        if percent && self.y.unit.is_some() {
            return Err("percent stacks use implicit %");
        }
        for (i, s) in self.series.iter().enumerate() {
            if !valid_text(&s.name, 40)
                || self.series[..i].iter().any(|p| p.name == s.name)
                || s.values.len() != n
                || s.values
                    .iter()
                    .any(|v| !valid_number(*v) || percent && *v < 0.)
                || n < 2 && matches!(s.kind, Line | Area | Band | Step | Sparkline)
            {
                return Err("invalid series");
            }
            if (s.kind == Band) != s.lower.is_some()
                || s.lower.as_ref().is_some_and(|l| {
                    l.len() != n
                        || l.iter()
                            .zip(&s.values)
                            .any(|(a, b)| !valid_number(*a) || a > b)
                })
            {
                return Err("invalid band");
            }
            if (s.markers || s.dashed) && !matches!(s.kind, Line | Step) {
                return Err("unsupported line style");
            }
            if self.stack != SpecStack::None
                && (!matches!(s.kind, Area | Bar) || s.kind != self.series[0].kind)
            {
                return Err("mixed stack");
            }
            if self.orientation == SpecOrientation::Horizontal && s.kind != Bar {
                return Err("horizontal requires bars");
            }
            if matches!(s.kind, Donut | Gauge | Sparkline)
                && (self.series.len() != 1
                    || !self.references.is_empty()
                    || self.y.domain.is_some()
                    || self.y.title.is_some()
                    || !matches!(self.x, SpecX::Category { .. }))
            {
                return Err("invalid standalone chart");
            }
            if s.kind == Donut
                && (n > 8 || s.values.iter().any(|v| *v < 0.) || s.values.iter().all(|v| *v == 0.))
            {
                return Err("invalid slices");
            }
            if s.kind == Gauge
                && (n != 1 || !(0.0..=100.).contains(&s.values[0]) || self.y.unit.is_some())
            {
                return Err("invalid gauge");
            }
        }
        let (first, last) = match &self.x {
            SpecX::Category { .. } => (0., (n - 1) as f64),
            SpecX::Numeric { values } => (values[0], values[n - 1]),
        };
        for r in &self.references {
            if !valid_text(&r.label, 40)
                || !valid_number(r.value)
                || r.axis == SpecAxis::X && !(first..=last).contains(&r.value)
            {
                return Err("invalid reference");
            }
        }
        if let Some([lo, hi]) = self.y.domain {
            let [min, max] = self.extent();
            if !valid_number(lo) || !valid_number(hi) || lo >= hi || lo > min || hi < max {
                return Err("invalid domain");
            }
        }
        Ok(())
    }

    // Running totals follow Tuika's native Stack. Never split signs implicitly.
    pub(crate) fn ranges(&self) -> Vec<Vec<[f64; 2]>> {
        let mut sums = vec![0.; self.series[0].values.len()];
        self.series
            .iter()
            .map(|s| {
                s.values
                    .iter()
                    .enumerate()
                    .map(|(i, &v)| {
                        if self.stack == SpecStack::None {
                            return [
                                s.lower.as_ref().map_or(
                                    if matches!(s.kind, SpecKind::Area | SpecKind::Bar) {
                                        0.
                                    } else {
                                        v
                                    },
                                    |l| l[i],
                                ),
                                v,
                            ];
                        }
                        let base = sums[i];
                        sums[i] += if self.stack == SpecStack::Percent {
                            let total: f64 = self.series.iter().map(|p| p.values[i]).sum();
                            if total == 0. { 0. } else { v / total * 100. }
                        } else {
                            v
                        };
                        [base, sums[i]]
                    })
                    .collect()
            })
            .collect()
    }

    fn extent(&self) -> [f64; 2] {
        // Include a full percentage scale even when every total is zero.
        // Avoid rejecting [0, 100] because of floating-point accumulation.
        let mut bounds = if self.stack == SpecStack::Percent {
            [0., 100.]
        } else {
            [f64::INFINITY, f64::NEG_INFINITY]
        };
        let samples = self
            .ranges()
            .into_iter()
            .flatten()
            .flatten()
            .filter(|_| self.stack != SpecStack::Percent);
        for v in samples.chain(
            self.references
                .iter()
                .filter(|r| r.axis == SpecAxis::Y)
                .map(|r| r.value),
        ) {
            bounds = [bounds[0].min(v), bounds[1].max(v)];
        }
        bounds
    }

    pub(crate) fn domain(&self) -> [f64; 2] {
        self.y.domain.unwrap_or_else(|| {
            let [a, b] = self.extent();
            if a == b && a == 0. {
                [0., 1.]
            } else {
                [a.min(0.), b.max(0.)]
            }
        })
    }
}
