//! Temperature series for the session detail view (Phase 8), kept out of
//! the egui code so they're testable without a GUI. Built up one sample at
//! a time (Phase 7), so a live session's chart is extended rather than
//! rebuilt from every sample on every frame.

use egui_plot::PlotPoint;
use storage::{SensorKind, TempReading};

/// Below this many readings a flat line is unremarkable: a real sensor can
/// hold steady for a short recording.
const MIN_READINGS_FOR_CONSTANT: usize = 60;

#[derive(Default)]
pub struct TempSeries {
    /// One chart line per sensor, in the order sensors first appear, as
    /// `(sensor, kind, points)`. A sensor missing from some samples
    /// (unreadable for a moment) just has fewer points there.
    pub lines: Vec<(String, SensorKind, Vec<PlotPoint>)>,
    /// Per sensor: its first reading, how many readings, and whether every
    /// one so far equalled the first.
    seen: Vec<(String, f32, usize, bool)>,
}

impl TempSeries {
    /// Adds one sample's readings at `x`.
    pub fn push(&mut self, x: f64, temps: &[TempReading]) {
        for t in temps {
            let point = PlotPoint::new(x, t.celsius as f64);
            match self
                .lines
                .iter_mut()
                .find(|(sensor, ..)| *sensor == t.sensor)
            {
                Some((_, _, points)) => points.push(point),
                None => self.lines.push((t.sensor.clone(), t.kind, vec![point])),
            }
            match self
                .seen
                .iter_mut()
                .find(|(sensor, ..)| *sensor == t.sensor)
            {
                Some((_, first, count, constant)) => {
                    *count += 1;
                    *constant &= t.celsius == *first;
                }
                None => self.seen.push((t.sensor.clone(), t.celsius, 1, true)),
            }
        }
    }

    /// Sensors that read exactly the same value for the whole session, with
    /// that value. Many desktop boards report a fixed placeholder through
    /// ACPI instead of a real sensor: the dev machine's one zone reads
    /// 27.85 °C even under full load. The agent can't tell (it only sees one
    /// reading at a time); over a whole recording it shows, and the UI says
    /// so rather than presenting the number as the motherboard's temperature.
    pub fn constant_sensors(&self) -> Vec<(String, f32)> {
        self.seen
            .iter()
            .filter(|(_, _, count, constant)| *constant && *count >= MIN_READINGS_FOR_CONSTANT)
            .map(|(sensor, value, ..)| (sensor.clone(), *value))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn readings(temps: &[(&str, SensorKind, f32)]) -> Vec<TempReading> {
        temps
            .iter()
            .map(|&(sensor, kind, celsius)| TempReading {
                sensor: sensor.into(),
                kind,
                celsius,
            })
            .collect()
    }

    fn xy(points: &[PlotPoint]) -> Vec<[f64; 2]> {
        points.iter().map(|p| [p.x, p.y]).collect()
    }

    #[test]
    fn one_series_per_sensor_in_order_of_appearance() {
        let mut s = TempSeries::default();
        s.push(1.0, &readings(&[("GPU", SensorKind::Gpu, 40.0)]));
        s.push(
            2.0,
            &readings(&[
                ("ACPI", SensorKind::Board, 28.0),
                ("GPU", SensorKind::Gpu, 41.0),
            ]),
        );
        s.push(3.0, &[]);
        let lines: Vec<_> = s
            .lines
            .iter()
            .map(|(sensor, kind, points)| (sensor.as_str(), *kind, xy(points)))
            .collect();
        assert_eq!(
            lines,
            vec![
                ("GPU", SensorKind::Gpu, vec![[1.0, 40.0], [2.0, 41.0]]),
                ("ACPI", SensorKind::Board, vec![[2.0, 28.0]]),
            ]
        );
        let mut empty = TempSeries::default();
        empty.push(1.0, &[]);
        assert!(empty.lines.is_empty());
    }

    #[test]
    fn a_sensor_stuck_at_one_value_for_a_whole_session_is_flagged() {
        let mut s = TempSeries::default();
        for i in 0..MIN_READINGS_FOR_CONSTANT {
            if i == 10 {
                // A short recording proves nothing either way.
                assert!(s.constant_sensors().is_empty());
            }
            s.push(
                i as f64,
                &readings(&[
                    ("ACPI", SensorKind::Board, 27.85),
                    ("GPU", SensorKind::Gpu, 40.0 + (i % 3) as f32),
                ]),
            );
        }
        assert_eq!(s.constant_sensors(), vec![("ACPI".to_string(), 27.85)]);
    }
}
