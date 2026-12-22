//! Progress on stderr: a line that updates in a terminal, or one line a minute in a log.

use std::io::{IsTerminal, Write};
use std::time::{Duration, Instant};

pub struct Progress {
    total: u64,
    done: u64,
    /// Tiles an earlier run had finished; they say nothing about this run's speed.
    before: u64,
    started: Instant,
    shown: Instant,
    terminal: bool,
}

impl Progress {
    pub fn new(total: u64, before: u64) -> Self {
        let now = Instant::now();
        Self {
            total,
            done: before,
            before,
            started: now,
            shown: now,
            terminal: std::io::stderr().is_terminal(),
        }
    }

    pub fn add(&mut self, tiles: u64, zoom: u8) {
        self.done += tiles;
        if !self.terminal && self.shown.elapsed() < Duration::from_secs(60) {
            return;
        }
        self.shown = Instant::now();
        let line = describe(
            zoom,
            self.done,
            self.before,
            self.total,
            self.started.elapsed().as_secs_f64(),
        );
        let mut err = std::io::stderr().lock();
        let _ = if self.terminal {
            write!(err, "\r\x1b[K{line}").and_then(|()| err.flush())
        } else {
            writeln!(err, "{line}")
        };
    }

    /// Removes the updating line, before other output.
    pub fn clear(&self) {
        if self.terminal {
            eprint!("\r\x1b[K");
        }
    }
}

fn describe(zoom: u8, done: u64, before: u64, total: u64, seconds: f64) -> String {
    let percent = done as f64 / total.max(1) as f64 * 100.0;
    let mut line = format!("zoom {zoom}: {done} of {total} tiles ({percent:.1}%)");
    let rate = (done - before) as f64 / seconds;
    // Early on the speed says little.
    if seconds >= 5.0 && rate > 0.0 {
        let left = (total - done) as f64 / rate;
        line += &format!(", {rate:.0} tiles/s, about {} left", duration(left));
    }
    line
}

fn duration(seconds: f64) -> String {
    let minutes = (seconds / 60.0).round() as u64;
    if seconds < 60.0 {
        format!("{seconds:.0} s")
    } else if minutes < 60 {
        format!("{minutes} min")
    } else {
        format!("{} h {} min", minutes / 60, minutes % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_counts_this_run_only() {
        assert_eq!(
            describe(12, 6_000, 5_000, 10_000, 10.0),
            "zoom 12: 6000 of 10000 tiles (60.0%), 100 tiles/s, about 40 s left"
        );
        assert_eq!(describe(3, 5, 0, 10, 0.1), "zoom 3: 5 of 10 tiles (50.0%)");
    }

    #[test]
    fn durations_are_readable() {
        assert_eq!(duration(29.0), "29 s");
        assert_eq!(duration(90.0), "2 min");
        assert_eq!(duration(3_600.0 * 5.5), "5 h 30 min");
    }
}
