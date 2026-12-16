//! 20 ms frames at 16 kHz. Keep 160 ms of lead-in for soft consonants.
pub type Frame = [f32; 320];

#[derive(Default)]
pub struct Segmenter {
    lead: std::collections::VecDeque<Frame>,
    pcm: Vec<f32>,
    voiced: usize,
    quiet: usize,
    noise: f32,
    peak: f32,
    width: usize,
}

pub enum Event {
    Sound(&'static str),
    Audio(Vec<f32>, bool),
}

impl Segmenter {
    pub fn push(&mut self, frame: Frame) -> Option<Event> {
        let rms = (frame.iter().map(|x| x*x).sum::<f32>() / 320.).sqrt();
        let peak = frame.iter().map(|x| x.abs()).fold(0., f32::max);
        if rms > (3.5 * self.noise).max(0.008) {
            if self.pcm.is_empty() {
                for f in self.lead.drain(..) { self.pcm.extend(f); }
            }
            self.voiced += 1;
            self.quiet = 0;
            self.peak = self.peak.max(peak);
            self.width += frame.iter().filter(|x| x.abs() > 0.045).count();
        } else if self.pcm.is_empty() {
            self.noise = self.noise * 0.96 + rms * 0.04;
            if self.lead.len() == 8 { self.lead.pop_front(); }
            self.lead.push_back(frame);
            return None;
        } else {
            self.quiet += 1;
        }
        self.pcm.extend(frame);
        if self.quiet >= 13 || self.pcm.len() >= 25 * 16000 ||
            (self.voiced <= 4 && self.quiet >= 5) {
            return self.finish();
        }
        if self.voiced >= 35 && self.voiced % 35 == 0 && self.quiet == 0 {
            return Some(Event::Audio(self.pcm.clone(), false));
        }
        None
    }

    pub fn finish(&mut self) -> Option<Event> {
        let old = std::mem::take(self);
        self.noise = old.noise;
        if old.voiced >= 6 {
            Some(Event::Audio(old.pcm, true))
        } else if old.voiced <= 4 && old.peak >= 0.18 && old.width >= 8 {
            // Short impulses have less sustained energy than claps. These are
            // visual hints only: doors, keyboards, etc. can look similar.
            Some(Event::Sound(if old.width < 100 { "Finger snap" } else { "Clap" }))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn impulses_never_become_commands() {
        for (width, label) in [(45, "Finger snap"), (240, "Clap")] {
            let mut s = Segmenter::default();
            let mut frame = [0.; 320];
            frame[..width].fill(0.4);
            s.push(frame);
            let event = (0..20).find_map(|_| s.push([0.;320]));
            assert!(matches!(event, Some(Event::Sound(name)) if name == label));
            assert!(s.finish().is_none());
        }
    }

    #[test]
    fn silence_endpoints_and_release() {
        let mut s = Segmenter::default();
        for _ in 0..100 { assert!(s.push([0.001;320]).is_none()); }
        for _ in 0..34 { assert!(s.push([0.05;320]).is_none()); }
        assert!(matches!(s.push([0.05;320]), Some(Event::Audio(_, false))));
        for _ in 0..12 { assert!(s.push([0.;320]).is_none()); }
        assert!(matches!(s.push([0.;320]), Some(Event::Audio(_, true))));
        assert!(s.finish().is_none());
        for _ in 0..12 { s.push([0.05;320]); }
        assert!(matches!(s.finish(), Some(Event::Audio(_, true))));
    }
}
