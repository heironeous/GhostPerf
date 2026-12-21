//! Table-driven metric definitions and parser for the agent's `live` reply:
//! `OK cpu_pct=12.3 mem_used_pct=45.6 gpu_pct=- cpu_temp_c=- gpu_temp_c=61.5
//! board_temp_c=27.9 fps=- age_ms=123 ts=1700000000123`, or `OK no_data_yet`.

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MetricScale {
    /// Fixed axis bounds (e.g. `0..=100` for percentages).
    Fixed(f32, f32),
    /// Auto-scaling to observed points with a minimum span so flat series stay calm.
    Auto { min_span: f32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum MetricKind {
    Cpu = 0,
    Ram = 1,
    Gpu = 2,
    Fps = 3,
}

pub const METRIC_COUNT: usize = 4;

#[derive(Debug, Clone, Copy)]
pub struct MetricSpec {
    pub kind: MetricKind,
    pub label: &'static str,
    pub unit: &'static str,
    pub scale: MetricScale,
    /// `(warn, hot)` thresholds when higher is worse; `None` when higher is better (FPS).
    pub warn_hot: Option<(f32, f32)>,
    /// Optional rows appear only when data is present (e.g. passive ETW FPS).
    pub optional: bool,
}

/// Single source of truth for the overlay's rows and sparklines: adding a new
/// metric here automatically gives it a row, formatting, scaling, and history.
pub const METRICS: [MetricSpec; METRIC_COUNT] = [
    MetricSpec {
        kind: MetricKind::Cpu,
        label: "CPU",
        unit: "%",
        scale: MetricScale::Fixed(0.0, 100.0),
        warn_hot: Some((70.0, 90.0)),
        optional: false,
    },
    MetricSpec {
        kind: MetricKind::Ram,
        label: "RAM",
        unit: "%",
        scale: MetricScale::Fixed(0.0, 100.0),
        warn_hot: Some((70.0, 90.0)),
        optional: false,
    },
    MetricSpec {
        kind: MetricKind::Gpu,
        label: "GPU",
        unit: "%",
        scale: MetricScale::Fixed(0.0, 100.0),
        warn_hot: Some((70.0, 90.0)),
        optional: false,
    },
    MetricSpec {
        kind: MetricKind::Fps,
        label: "FPS",
        unit: "",
        scale: MetricScale::Auto { min_span: 30.0 },
        warn_hot: None,
        optional: true,
    },
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LiveReading {
    pub cpu_pct: f32,
    pub mem_used_pct: Option<f32>,
    pub gpu_pct: Option<f32>,
    /// Hottest sensor of each kind, °C.
    pub cpu_temp_c: Option<f32>,
    pub gpu_temp_c: Option<f32>,
    pub board_temp_c: Option<f32>,
    /// Live foreground/present FPS when passive ETW FPS tracking is active.
    pub fps: Option<f32>,
    pub age_ms: i64,
    /// When the sample was taken (ms since the epoch), to ask for the next
    /// one with `live <ts>`. `None` from an agent that predates it.
    pub ts: Option<i64>,
}

impl LiveReading {
    pub fn value(&self, kind: MetricKind) -> Option<f32> {
        match kind {
            MetricKind::Cpu => Some(self.cpu_pct),
            MetricKind::Ram => self.mem_used_pct,
            MetricKind::Gpu => self.gpu_pct,
            MetricKind::Fps => self.fps,
        }
    }

    pub fn temp(&self, kind: MetricKind) -> Option<f32> {
        match kind {
            MetricKind::Cpu => self.cpu_temp_c,
            MetricKind::Gpu => self.gpu_temp_c,
            MetricKind::Ram | MetricKind::Fps => None,
        }
    }

    pub fn values(&self) -> [Option<f32>; METRIC_COUNT] {
        [
            Some(self.cpu_pct),
            self.mem_used_pct,
            self.gpu_pct,
            self.fps,
        ]
    }
}

/// `None` for `no_data_yet`, an `ERR ...` reply, or anything else
/// unparsable — the caller treats all of those as "nothing to show yet",
/// not a crash.
pub fn parse(reply: &str) -> Option<LiveReading> {
    let rest = reply.strip_prefix("OK ")?;
    if rest == "no_data_yet" {
        return None;
    }

    let mut cpu_pct = None;
    let mut mem_used_pct = None;
    let mut gpu_pct = None;
    let mut cpu_temp_c = None;
    let mut gpu_temp_c = None;
    let mut board_temp_c = None;
    let mut fps = None;
    let mut age_ms = None;
    let mut ts = None;
    for field in rest.split(' ') {
        let (key, value) = field.split_once('=')?;
        match key {
            "cpu_pct" => cpu_pct = value.parse().ok(),
            "mem_used_pct" => mem_used_pct = value.parse().ok(),
            "gpu_pct" => gpu_pct = value.parse().ok(),
            "cpu_temp_c" => cpu_temp_c = value.parse().ok(),
            "gpu_temp_c" => gpu_temp_c = value.parse().ok(),
            "board_temp_c" => board_temp_c = value.parse().ok(),
            "fps" => fps = value.parse().ok(),
            "age_ms" => age_ms = value.parse().ok(),
            "ts" => ts = value.parse().ok(),
            _ => {}
        }
    }

    Some(LiveReading {
        cpu_pct: cpu_pct?,
        mem_used_pct,
        gpu_pct,
        cpu_temp_c,
        gpu_temp_c,
        board_temp_c,
        fps,
        age_ms: age_ms?,
        ts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_full_reading() {
        let r =
            parse("OK cpu_pct=12.3 mem_used_pct=45.6 gpu_pct=7.0 fps=144.0 age_ms=123").unwrap();
        assert_eq!(r.cpu_pct, 12.3);
        assert_eq!(r.mem_used_pct, Some(45.6));
        assert_eq!(r.gpu_pct, Some(7.0));
        assert_eq!(r.fps, Some(144.0));
        assert_eq!(r.age_ms, 123);
        assert_eq!(r.ts, None, "an agent from before `ts`");
        let r = parse("OK cpu_pct=1.0 age_ms=5 ts=1700000000123").unwrap();
        assert_eq!(r.ts, Some(1_700_000_000_123));
        assert_eq!(r.fps, None);
    }

    #[test]
    fn dash_fields_are_none_not_zero() {
        let r = parse("OK cpu_pct=1.0 mem_used_pct=- gpu_pct=- fps=- age_ms=0").unwrap();
        assert_eq!(r.mem_used_pct, None);
        assert_eq!(r.gpu_pct, None);
        assert_eq!(r.fps, None);
    }

    #[test]
    fn no_data_yet_is_none() {
        assert_eq!(parse("OK no_data_yet"), None);
    }

    #[test]
    fn an_error_reply_is_none() {
        assert_eq!(parse("ERR unknown command 'live'"), None);
    }

    #[test]
    fn garbage_is_none_not_a_panic() {
        assert_eq!(parse(""), None);
        assert_eq!(parse("OK"), None);
        assert_eq!(parse("OK cpu_pct=notanumber age_ms=1"), None);
    }

    #[test]
    fn parses_temperatures() {
        let r = parse(
            "OK cpu_pct=12.3 mem_used_pct=45.6 gpu_pct=7.0 cpu_temp_c=64.0 gpu_temp_c=61.5 \
             board_temp_c=27.9 age_ms=1",
        )
        .unwrap();
        assert_eq!(
            (r.cpu_temp_c, r.gpu_temp_c, r.board_temp_c),
            (Some(64.0), Some(61.5), Some(27.9))
        );
    }

    #[test]
    fn field_order_does_not_matter() {
        let r = parse("OK age_ms=5 gpu_pct=1.0 cpu_pct=2.0 mem_used_pct=3.0").unwrap();
        assert_eq!(r.cpu_pct, 2.0);
        assert_eq!(r.age_ms, 5);
    }
}
