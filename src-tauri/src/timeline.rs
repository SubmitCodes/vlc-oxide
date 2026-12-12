use crate::models::VlcStatus;

const SEEK_THRESHOLD_SECONDS: f64 = 3.0;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TimelineWindow {
    pub start: Option<i64>,
    pub end: Option<i64>,
}

fn compute_window(now_ms: i64, elapsed: i64, duration: i64, rate: f64) -> TimelineWindow {
    let now_seconds = now_ms.div_euclid(1000);
    let safe_rate = if rate > 0.0 { rate } else { 1.0 };
    let start = now_seconds - ((elapsed as f64) / safe_rate).floor() as i64;

    if duration <= 0 || duration >= 86_400 {
        return TimelineWindow {
            start: Some(start),
            end: None,
        };
    }

    let end = now_seconds + (((duration - elapsed) as f64) / safe_rate).floor() as i64;
    TimelineWindow {
        start: Some(start),
        end: Some(end),
    }
}

pub struct Timeline {
    epoch: u64,
    window: TimelineWindow,
    last_plid: Option<i64>,
    last_stream_sig: Option<String>,
    last_playing: bool,
    last_rate: f64,
    last_elapsed: i64,
    last_polled_at_ms: i64,
}

impl Default for Timeline {
    fn default() -> Self {
        Self::new()
    }
}

impl Timeline {
    pub fn new() -> Self {
        Self {
            epoch: 0,
            window: TimelineWindow::default(),
            last_plid: None,
            last_stream_sig: None,
            last_playing: false,
            last_rate: 1.0,
            last_elapsed: 0,
            last_polled_at_ms: 0,
        }
    }

    pub fn current_epoch(&self) -> u64 {
        self.epoch
    }

    pub fn reset(&mut self) {
        self.window = TimelineWindow::default();
        self.last_plid = None;
        self.last_stream_sig = None;
        self.last_playing = false;
        self.last_rate = 1.0;
        self.last_elapsed = 0;
        self.last_polled_at_ms = 0;
    }

    pub fn update(&mut self, status: &VlcStatus, now_ms: i64) -> TimelineWindow {
        let is_playing = status.status == "playing";
        let plid = status.plid;
        let elapsed = status.playback.time;
        let duration = status.playback.duration;
        let rate = status.playback.rate;

        let stream_sig = if plid.is_none() {
            Some(format!(
                "{}|{}",
                status.media.title.as_deref().unwrap_or(""),
                duration
            ))
        } else {
            None
        };

        let track_changed =
            plid != self.last_plid || (plid.is_none() && stream_sig != self.last_stream_sig);
        let resumed = is_playing && !self.last_playing;
        let rate_changed = (rate - self.last_rate).abs() > f64::EPSILON;
        let seeked = self.drifted_beyond_threshold(now_ms, elapsed, is_playing, track_changed);

        if !is_playing {
            self.window = TimelineWindow::default();
        } else if track_changed || resumed || rate_changed || seeked {
            self.epoch += 1;
            self.window = compute_window(now_ms, elapsed, duration, rate);
        }

        self.last_plid = plid;
        self.last_stream_sig = stream_sig;
        self.last_playing = is_playing;
        self.last_rate = rate;
        self.last_elapsed = elapsed;
        self.last_polled_at_ms = now_ms;

        self.window
    }

    fn drifted_beyond_threshold(
        &self,
        now_ms: i64,
        elapsed: i64,
        is_playing: bool,
        track_changed: bool,
    ) -> bool {
        if track_changed || !is_playing || !self.last_playing {
            return false;
        }
        let since_poll = (now_ms - self.last_polled_at_ms) as f64 / 1000.0;
        let expected = self.last_elapsed as f64 + since_poll * self.last_rate;
        ((elapsed as f64) - expected).abs() > SEEK_THRESHOLD_SECONDS
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{VlcMedia, VlcPlayback};

    fn playing(plid: Option<i64>, time: i64, duration: i64) -> VlcStatus {
        VlcStatus {
            active: true,
            status: "playing".into(),
            timestamp: 0,
            plid,
            playback: VlcPlayback {
                position: 0.1,
                time,
                duration,
                rate: 1.0,
            },
            media_type: "audio".into(),
            media: VlcMedia {
                title: Some("Song".into()),
                ..Default::default()
            },
            video_info: None,
        }
    }

    #[test]
    fn bumps_epoch_on_track_change_and_seek_but_not_normal_progress() {
        let mut tl = Timeline::new();
        let w1 = tl.update(&playing(Some(1), 10, 200), 100_000);
        assert_eq!(tl.current_epoch(), 1);
        assert_eq!(w1.start, Some(90));
        assert_eq!(w1.end, Some(290));

        // Normal 2s playback advance keeps epoch unchanged.
        let w2 = tl.update(&playing(Some(1), 12, 200), 102_000);
        assert_eq!(tl.current_epoch(), 1);
        assert_eq!(w2, w1);

        // Seeking forward 30s bumps epoch.
        let w3 = tl.update(&playing(Some(1), 45, 200), 104_000);
        assert_eq!(tl.current_epoch(), 2);
        assert_eq!(w3.start, Some(59));
    }
}
