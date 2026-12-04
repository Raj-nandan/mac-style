use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimerMode {
    Pomodoro,
    Focus,
    Break,
}

impl TimerMode {
    pub fn seconds(self) -> u64 {
        match self {
            TimerMode::Pomodoro => 25 * 60,
            TimerMode::Focus => 15 * 60,
            TimerMode::Break => 5 * 60,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            TimerMode::Pomodoro => "25m",
            TimerMode::Focus => "15m",
            TimerMode::Break => "5m",
        }
    }
}

pub struct TimerState {
    pub mode: TimerMode,
    pub remaining_secs: u64,
    pub running: bool,
    pub active: bool,
    last_second_tick: Option<Instant>,
    pub completed: bool,
}

impl TimerState {
    pub fn new() -> Self {
        let mode = TimerMode::Pomodoro;
        Self {
            mode,
            remaining_secs: mode.seconds(),
            running: false,
            active: false,
            last_second_tick: None,
            completed: false,
        }
    }

    pub fn set_mode(&mut self, mode: TimerMode) {
        self.mode = mode;
        self.remaining_secs = mode.seconds();
        self.running = false;
        self.active = false;
        self.last_second_tick = None;
        self.completed = false;
    }

    pub fn toggle_run(&mut self, now: Instant) {
        if self.remaining_secs == 0 {
            self.remaining_secs = self.mode.seconds();
            self.completed = false;
        }
        self.active = true;
        self.running = !self.running;
        self.last_second_tick = if self.running { Some(now) } else { None };
    }

    pub fn reset(&mut self) {
        self.remaining_secs = self.mode.seconds();
        self.running = false;
        self.active = false;
        self.last_second_tick = None;
        self.completed = false;
    }

    pub fn progress(&self) -> f32 {
        let total = self.mode.seconds().max(1) as f32;
        1.0 - (self.remaining_secs as f32 / total)
    }

    pub fn formatted_remaining(&self) -> String {
        let mins = self.remaining_secs / 60;
        let secs = self.remaining_secs % 60;
        format!("{mins:02}:{secs:02}")
    }

    pub fn tick(&mut self, now: Instant) -> bool {
        if !self.running {
            return false;
        }
        let Some(last) = self.last_second_tick else {
            self.last_second_tick = Some(now);
            return false;
        };

        let elapsed = now.saturating_duration_since(last);
        if elapsed < Duration::from_secs(1) {
            return false;
        }

        let steps = elapsed.as_secs();
        self.last_second_tick = Some(last + Duration::from_secs(steps));

        if self.remaining_secs <= steps {
            self.remaining_secs = 0;
            self.running = false;
            self.completed = true;
        } else {
            self.remaining_secs -= steps;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_down_and_completes() {
        let t0 = Instant::now();
        let mut timer = TimerState::new();
        timer.set_mode(TimerMode::Break);
        timer.toggle_run(t0);

        assert!(!timer.tick(t0 + Duration::from_millis(500)));
        assert!(timer.tick(t0 + Duration::from_secs(1)));
        assert_eq!(timer.remaining_secs, 299);

        assert!(timer.tick(t0 + Duration::from_secs(305)));
        assert_eq!(timer.remaining_secs, 0);
        assert!(!timer.running);
        assert!(timer.active);
        assert!(timer.completed);

        timer.reset();
        assert!(!timer.active);
        assert!(!timer.running);
    }
}
