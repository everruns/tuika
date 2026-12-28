use crate::{
    Axis, Chart, ChartSpec, Domain, Point, Reference, Series, SpecAxis, SpecKind, SpecOrientation,
    SpecStack, SpecX, Stack,
};

impl Chart {
    /// Build a native view from the shared Channelkit chart vocabulary.
    /// Returns a validation error before constructing any partial view.
    /// Gauge and sparkline use native donut and line primitives.
    pub fn from_spec(spec: &ChartSpec) -> Result<Self, &'static str> {
        spec.validate()?;
        let mut chart = Self::new().title(&spec.title);
        let mut x = Axis::new();
        let first = &spec.series[0];
        if let SpecX::Category { labels } = &spec.x {
            match first.kind {
                SpecKind::Donut => {
                    for (label, &v) in labels.iter().zip(&first.values) {
                        chart = chart.series(Series::donut(label, [Point::new(0., v)]));
                    }
                    return Ok(chart);
                }
                SpecKind::Gauge => {
                    let used = first.values[0];
                    return Ok(chart
                        .series(Series::donut(&labels[0], [Point::new(0., used)]))
                        .series(Series::donut("Remaining", [Point::new(0., 100. - used)]))
                        .center(format!("{used}%")));
                }
                _ => x = x.categories(labels.iter().cloned()),
            }
        }
        let [lo, hi] = spec.domain();
        let mut y = Axis::new();
        if let Some(title) = &spec.y.title {
            y = y.title(title);
        }
        if spec.stack == SpecStack::Percent {
            y = y.format(|v| format!("{v:.0}%"));
        } else if let Some(unit) = spec.y.unit.clone() {
            y = y.format(move |v| format!("{v} {unit}"));
        }
        if first.kind == SpecKind::Sparkline {
            x = Axis::hidden();
            y = Axis::hidden();
            chart = chart.legend(false);
        }
        chart = chart
            .x_axis(x)
            .y_axis(y)
            .y_domain(Domain::new(lo, hi).ok_or("invalid domain")?)
            .stack(match spec.stack {
                SpecStack::Normal => Stack::Normal,
                SpecStack::Percent => Stack::Percent,
                SpecStack::None => Stack::None,
            });
        if spec.orientation == SpecOrientation::Horizontal {
            chart = chart.horizontal();
        }
        let points = |values: &[f64]| {
            values
                .iter()
                .enumerate()
                .map(|(i, &v)| {
                    Point::new(
                        match &spec.x {
                            SpecX::Category { .. } => i as f64,
                            SpecX::Numeric { values } => values[i],
                        },
                        v,
                    )
                })
                .collect::<Vec<_>>()
        };
        for s in &spec.series {
            let p = points(&s.values);
            let mut series = match s.kind {
                SpecKind::Line | SpecKind::Sparkline => Series::line(&s.name, p),
                SpecKind::Area => Series::area(&s.name, p),
                SpecKind::Bar => Series::bar(&s.name, p),
                SpecKind::Step => Series::step(&s.name, p),
                SpecKind::Scatter => Series::scatter(&s.name, p),
                SpecKind::Band => Series::band(
                    &s.name,
                    points(s.lower.as_deref().ok_or("missing lower edge")?),
                    p,
                ),
                SpecKind::Donut | SpecKind::Gauge => return Err("invalid standalone chart"),
            };
            if s.markers {
                series = series.markers();
            }
            if s.dashed {
                series = series.dashed();
            }
            chart = chart.series(series);
        }
        for r in &spec.references {
            let mut line = match r.axis {
                SpecAxis::X => Reference::position(r.value),
                SpecAxis::Y => Reference::value(r.value),
            }
            .label(&r.label);
            if r.dashed {
                line = line.dashed();
            }
            chart = chart.reference(line);
        }
        Ok(chart)
    }
}

#[test]
fn channelkit_documents_render_in_cells() {
    use crate::plan::Geometry;
    use crate::tests::{grid_of, plan_of, render_to};
    let cases: serde_json::Value = serde_json::from_str(include_str!("chart_cases.json")).unwrap();
    for case in cases["valid"].as_array().unwrap() {
        let mut spec = ChartSpec::parse(&case.to_string()).unwrap();
        let chart = Chart::from_spec(&spec).unwrap();
        let (buf, rect) = render_to(&chart, 80, 20);
        assert!(grid_of(&buf, rect).contains(&spec.title));
        assert_eq!(
            chart.horizontal,
            spec.orientation == SpecOrientation::Horizontal
        );
        assert_eq!(chart.references.len(), spec.references.len());
        // Compare the independent native planner with the portable intervals.
        let plan = plan_of(&chart);
        if !plan.radial {
            assert_eq!([plan.model.y.min, plan.model.y.max], spec.domain());
            assert_eq!(plan.marks.len(), spec.series.len());
            for (mark, expected) in plan.marks.iter().zip(spec.ranges()) {
                let actual: Vec<_> = match &mark.geometry {
                    Geometry::Bars { bars, .. } => bars.iter().map(|b| [b.y0, b.y1]).collect(),
                    Geometry::Band { upper, lower } | Geometry::Fill { upper, lower } => {
                        lower.iter().zip(upper).map(|(a, b)| [a.y, b.y]).collect()
                    }
                    Geometry::Path { points, .. } | Geometry::Points(points) => {
                        points.iter().map(|p| [p.y, p.y]).collect()
                    }
                    Geometry::Arcs(_) => panic!("unexpected radial geometry"),
                };
                assert_eq!(actual, expected);
            }
        }
        spec.series.clear();
        assert!(Chart::from_spec(&spec).is_err());
    }
    for case in cases["invalid"].as_array().unwrap() {
        assert!(ChartSpec::parse(&case.to_string()).is_err());
    }
}
