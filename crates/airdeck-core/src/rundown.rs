use crate::error::{AirDeckError, Result};
use crate::model::{OperatingMode, Segment, SegmentKind};
use uuid::Uuid;

/// Ordered rundown queue and standard playback queue scheduler.
/// Pure Rust, zero UI dependencies.
#[derive(Debug, Clone, Default)]
pub struct RundownScheduler {
    pub rundown: Vec<Segment>,
    pub standard_queue: Vec<Segment>,
    pub active_rundown_index: Option<usize>,
    pub active_standard_index: Option<usize>,
    /// In Channel mode, loop seamlessly back to the top of the rundown after the last segment.
    pub loop_channel: bool,
}

impl RundownScheduler {
    pub fn new(rundown: Vec<Segment>, standard_queue: Vec<Segment>) -> Self {
        let active_rundown_index = rundown.iter().position(Segment::is_playable);
        let active_standard_index = standard_queue.iter().position(Segment::is_playable);
        Self {
            rundown,
            standard_queue,
            active_rundown_index,
            active_standard_index,
            loop_channel: true,
        }
    }

    pub fn queue(&self, mode: OperatingMode) -> &[Segment] {
        match mode {
            OperatingMode::Channel => &self.rundown,
            OperatingMode::Standard => &self.standard_queue,
        }
    }

    pub fn queue_mut(&mut self, mode: OperatingMode) -> &mut Vec<Segment> {
        match mode {
            OperatingMode::Channel => &mut self.rundown,
            OperatingMode::Standard => &mut self.standard_queue,
        }
    }

    pub fn active_index(&self, mode: OperatingMode) -> Option<usize> {
        match mode {
            OperatingMode::Channel => self.active_rundown_index,
            OperatingMode::Standard => self.active_standard_index,
        }
    }

    fn set_active_index(&mut self, mode: OperatingMode, idx: Option<usize>) {
        match mode {
            OperatingMode::Channel => self.active_rundown_index = idx,
            OperatingMode::Standard => self.active_standard_index = idx,
        }
    }

    pub fn active_segment(&self, mode: OperatingMode) -> Option<&Segment> {
        let idx = self.active_index(mode)?;
        self.queue(mode).get(idx)
    }

    pub fn add_segment(&mut self, mode: OperatingMode, segment: Segment) -> usize {
        let queue = self.queue_mut(mode);
        queue.push(segment);
        let new_idx = queue.len() - 1;
        if self.active_index(mode).is_none() && self.queue(mode)[new_idx].is_playable() {
            self.set_active_index(mode, Some(new_idx));
        }
        new_idx
    }

    pub fn remove_segment(&mut self, mode: OperatingMode, id: Uuid) -> Result<Segment> {
        let active_id = self.active_segment(mode).map(|s| s.id);
        let queue = self.queue_mut(mode);
        let pos = queue
            .iter()
            .position(|s| s.id == id)
            .ok_or(AirDeckError::SegmentNotFound(id))?;
        let removed = queue.remove(pos);

        let new_active = if queue.is_empty() {
            None
        } else if active_id == Some(id) {
            // Select the next playable item at or after `pos`, or wrap to first playable
            (pos..queue.len())
                .find(|&i| queue[i].is_playable())
                .or_else(|| (0..pos).find(|&i| queue[i].is_playable()))
        } else {
            active_id.and_then(|aid| queue.iter().position(|s| s.id == aid))
        };
        self.set_active_index(mode, new_active);
        Ok(removed)
    }

    /// Reorder a segment from `from_index` to `to_index` (supports drag-and-drop and button moves),
    /// preserving the currently active segment identity.
    pub fn move_segment(
        &mut self,
        mode: OperatingMode,
        from_index: usize,
        to_index: usize,
    ) -> bool {
        let active_id = self.active_segment(mode).map(|s| s.id);
        let queue = self.queue_mut(mode);
        if from_index >= queue.len() || to_index >= queue.len() || from_index == to_index {
            return false;
        }
        let item = queue.remove(from_index);
        queue.insert(to_index, item);

        if let Some(aid) = active_id {
            let new_idx = queue.iter().position(|s| s.id == aid);
            self.set_active_index(mode, new_idx);
        }
        true
    }

    pub fn move_up(&mut self, mode: OperatingMode, id: Uuid) -> bool {
        let Some(pos) = self.queue(mode).iter().position(|s| s.id == id) else {
            return false;
        };
        if pos == 0 {
            return false;
        }
        self.move_segment(mode, pos, pos - 1)
    }

    pub fn move_down(&mut self, mode: OperatingMode, id: Uuid) -> bool {
        let len = self.queue(mode).len();
        let Some(pos) = self.queue(mode).iter().position(|s| s.id == id) else {
            return false;
        };
        if pos + 1 >= len {
            return false;
        }
        self.move_segment(mode, pos, pos + 1)
    }

    pub fn cycle_segment_kind(&mut self, mode: OperatingMode, id: Uuid) -> Option<SegmentKind> {
        let seg = self.queue_mut(mode).iter_mut().find(|s| s.id == id)?;
        seg.kind = seg.kind.cycle();
        seg.is_commercial_pod_clip = seg.kind.is_break_content();
        Some(seg.kind)
    }

    /// Direct broadcast TAKE selection of a specific segment by UUID.
    pub fn take_segment(&mut self, mode: OperatingMode, id: Uuid) -> Result<Segment> {
        let pos = self
            .queue(mode)
            .iter()
            .position(|s| s.id == id)
            .ok_or(AirDeckError::SegmentNotFound(id))?;
        let seg = self.queue(mode)[pos].clone();
        if !seg.is_playable() {
            return Err(AirDeckError::MissingFile(match &seg.source {
                crate::model::MediaSource::LocalFile { path, .. } => path.clone(),
                crate::model::MediaSource::StreamUrl { url } => url.into(),
            }));
        }
        self.set_active_index(mode, Some(pos));
        Ok(seg)
    }

    /// Take by 0-based index (for numeric hotkeys 1-9).
    pub fn take_index(&mut self, mode: OperatingMode, index: usize) -> Result<Segment> {
        let id = self
            .queue(mode)
            .get(index)
            .map(|s| s.id)
            .ok_or_else(|| AirDeckError::SegmentNotFound(Uuid::nil()))?;
        self.take_segment(mode, id)
    }

    /// Peek at the next playable segment after the active one (used for gapless prefetching).
    pub fn peek_next_playable(&self, mode: OperatingMode) -> Option<(usize, &Segment)> {
        let queue = self.queue(mode);
        if queue.is_empty() {
            return None;
        }
        let start = self.active_index(mode).map(|i| i + 1).unwrap_or(0);
        for i in start..queue.len() {
            if queue[i].is_playable() {
                return Some((i, &queue[i]));
            }
        }
        if mode == OperatingMode::Channel && self.loop_channel {
            for i in 0..start.min(queue.len()) {
                if queue[i].is_playable() {
                    return Some((i, &queue[i]));
                }
            }
        }
        None
    }

    /// Advance to the next playable segment.
    pub fn advance_next(&mut self, mode: OperatingMode) -> Option<Segment> {
        let (next_idx, seg) = self.peek_next_playable(mode)?;
        let cloned = seg.clone();
        self.set_active_index(mode, Some(next_idx));
        Some(cloned)
    }

    /// Step backward to the previous playable segment.
    pub fn step_prev(&mut self, mode: OperatingMode) -> Option<Segment> {
        let queue = self.queue(mode);
        if queue.is_empty() {
            return None;
        }
        let current = self.active_index(mode).unwrap_or(0);
        for i in (0..current).rev() {
            if queue[i].is_playable() {
                let cloned = queue[i].clone();
                self.set_active_index(mode, Some(i));
                return Some(cloned);
            }
        }
        if mode == OperatingMode::Channel && self.loop_channel {
            for i in (current..queue.len()).rev() {
                if queue[i].is_playable() {
                    let cloned = queue[i].clone();
                    self.set_active_index(mode, Some(i));
                    return Some(cloned);
                }
            }
        }
        None
    }

    /// Update a segment's discovered duration (e.g. once libmpv reports duration).
    pub fn update_duration(&mut self, id: Uuid, duration_secs: f64) {
        if !duration_secs.is_finite() || duration_secs <= 0.0 {
            return;
        }
        for seg in self.rundown.iter_mut().chain(self.standard_queue.iter_mut()) {
            if seg.id == id {
                seg.duration_secs = Some(duration_secs);
            }
        }
    }

    pub fn missing_count(&self, mode: OperatingMode) -> usize {
        self.queue(mode)
            .iter()
            .filter(|s| !s.is_playable())
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Availability;

    fn make_seg(title: &str, playable: bool) -> Segment {
        let mut s = Segment::new_stream(
            format!("https://example.com/{title}.mp4"),
            Some(title.to_string()),
            SegmentKind::Program,
        );
        if !playable {
            s.availability = Availability::Missing {
                last_known_path: format!("/missing/{title}.mp4"),
            };
        }
        s
    }

    #[test]
    fn skips_missing_files_and_loops_channel_rundown() {
        let s1 = make_seg("Show A", true);
        let s2 = make_seg("Missing Show", false);
        let s3 = make_seg("Show B", true);
        let mut sched = RundownScheduler::new(vec![s1.clone(), s2, s3.clone()], vec![]);
        assert_eq!(sched.active_segment(OperatingMode::Channel).unwrap().id, s1.id);

        let next = sched.advance_next(OperatingMode::Channel).unwrap();
        assert_eq!(next.id, s3.id);

        // Loops back to Show A in Channel mode
        let looped = sched.advance_next(OperatingMode::Channel).unwrap();
        assert_eq!(looped.id, s1.id);
    }

    #[test]
    fn reorder_preserves_active_segment() {
        let s1 = make_seg("One", true);
        let s2 = make_seg("Two", true);
        let s3 = make_seg("Three", true);
        let mut sched = RundownScheduler::new(vec![s1.clone(), s2.clone(), s3.clone()], vec![]);
        sched.take_segment(OperatingMode::Channel, s2.id).unwrap();
        assert_eq!(sched.active_index(OperatingMode::Channel), Some(1));

        assert!(sched.move_segment(OperatingMode::Channel, 1, 2));
        assert_eq!(sched.active_index(OperatingMode::Channel), Some(2));
        assert_eq!(sched.active_segment(OperatingMode::Channel).unwrap().id, s2.id);
    }
}
