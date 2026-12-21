//! No-op ETW FPS tracker for non-Windows dev builds.

use super::FrameSummary;

pub struct FpsTracker;

impl FpsTracker {
    pub fn new(_enabled: bool) -> Self {
        Self
    }

    pub fn set_enabled(&mut self, _enabled: bool) {}

    pub fn take_summary(&mut self, _elapsed_secs: f64) -> Option<FrameSummary> {
        None
    }
}
